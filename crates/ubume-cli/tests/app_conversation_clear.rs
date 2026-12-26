//! `/clear` and the startup flows of the conversation hooks.

mod app_conversation;
mod app_support;

use app_conversation::{notices, seed, titles, user};
use app_support::{app, prepared, run_app, run_app_shown};
use ubume_cli::app::conversation::use_active_conversation::append_conversation_message;
use ubume_cli::app::conversation::use_clear_conversation::{begin_clear, end_clear, handle_clear};

#[test]
fn a_clear_is_refused_while_a_prompt_is_submitted_or_another_switch_is_under_way() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, _| {
        app.state.submission = true;
        assert!(!begin_clear(app));
        app.state.submission = false;
        app.state.recovery = true;
        assert!(!begin_clear(app));
        assert_eq!(
            app.state.pipeline_generation, 0,
            "a refused clear abandons nothing"
        );
        app.state.recovery = false;
        assert!(begin_clear(app));
        assert_eq!(app.state.pipeline_generation, 1);
        assert!(app.state.recovery);
        assert!(!begin_clear(app), "a second clear waits for the first");
    });
}

#[test]
fn a_failed_clear_reports_and_gives_up_the_guard() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        assert!(begin_clear(app));
        end_clear(
            app,
            cx,
            Err("Current chat could not be saved: disk".to_string()),
        );
    });
    assert!(!app.state.recovery);
    assert_eq!(
        notices(&app),
        vec![(
            "error: Clear failed".to_string(),
            "Current chat could not be saved: disk".to_string()
        )]
    );
}

#[test]
fn a_successful_clear_reports_nothing_and_runs_a_waiting_quit() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        assert!(begin_clear(app));
        end_clear(app, cx, Ok(()));
    });
    assert!(!app.state.recovery);
    assert!(titles(&app).is_empty());
}

#[test]
fn clear_saves_detaches_and_shows_the_home_screen() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let (_, grid) = run_app_shown(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("before clear"));
        handle_clear(app, cx);
    });
    assert!(app.state.active_conversation.is_none());
    assert!(!app.state.recovery);
    assert!(grid.text().iter().all(|row| !row.contains("before clear")));
    assert_eq!(app_conversation::store(&host, "x").list().len(), 1);
}

#[test]
fn startup_resume_opens_the_named_conversation() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    let mut app = app(&host, &["--resume", "chat_a"]);
    let (_, grid) = run_app_shown(&mut app, |_, cx| {
        cx.set_timeout(std::time::Duration::from_millis(500), |_, cx| cx.exit(0));
    });
    assert_eq!(
        app.state
            .active_conversation
            .as_ref()
            .map(|c| c.metadata.id.as_str()),
        Some("chat_a")
    );
    assert!(
        grid.text().iter().any(|row| row.contains("a_PROMPT")),
        "{:?}",
        grid.text()
    );
}

#[test]
fn startup_resume_of_a_missing_conversation_says_resume_failed() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &["--resume", "chat_missing"]);
    let (_, grid) = run_app_shown(&mut app, |_, cx| {
        cx.set_timeout(std::time::Duration::from_millis(500), |_, cx| cx.exit(0));
    });
    assert!(app.state.active_conversation.is_none());
    assert!(
        grid.text().iter().any(|row| row.contains("Resume failed")),
        "{:?}",
        grid.text()
    );
}
