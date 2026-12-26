//! Resuming a saved conversation along the paths nobody had run: the chat being left cannot be
//! saved, a file recovery is unfinished or fails, another process owns the conversation or the
//! workspace, and the answer arrives after a cancel at each wait.

mod app_support;
mod gaps_conversation;

use std::time::Duration;

use app_support::{app, prepared, run_app, run_app_shown};
use gaps_conversation::{
    active_id, break_saving, checkpoint_dir, locked, notice, notices, on_screen, seed, titles,
    user, write,
};
use ubume_cli::app::conversation::use_active_conversation::append_conversation_message;
use ubume_cli::app::conversation::use_resume_flows::{cancel_resume, resume_conversation};
use ubume_cli::runtime::later::Later;
use ubume_core::session::types::Screen;

fn errors(app: &ubume_cli::app::App) -> Vec<(String, String)> {
    notices(app)
        .into_iter()
        .filter(|(title, _)| title.starts_with("error: "))
        .collect()
}

#[test]
fn a_resume_gives_up_when_the_chat_being_left_cannot_be_saved() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    let mut app = app(&host, &[]);
    let inner = host.clone();
    let (_, grid) = run_app_shown(&mut app, move |app, cx| {
        append_conversation_message(app, cx, user("unsaved words"));
        let id = active_id(app).expect("a conversation");
        break_saving(&inner, &id);
        let _ = resume_conversation(app, cx, "chat_a");
    });
    // The old chat stays, the target was never locked, nothing is left set.
    assert_ne!(active_id(&app).as_deref(), Some("chat_a"));
    assert!(active_id(&app).is_some());
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert!(!app.state.recovery);
    assert!(!app.state.resume_loading.get());
    assert!(!locked(&host, "chat_a"));
    assert!(!locked(&host, "execution"));
    let errors = errors(&app);
    let titles: Vec<_> = errors.iter().map(|(title, _)| title.as_str()).collect();
    assert_eq!(
        titles,
        ["error: Session save failed", "error: Resume failed"]
    );
    assert_eq!(
        errors[1].1,
        format!(
            "Current chat could not be saved: {}",
            app.state.last_save_error.clone().expect("remembered")
        )
    );
    assert!(on_screen(&grid, "Resume failed"), "{:?}", grid.text());
    assert!(!titles.contains(&"Conversation resumed"));
}

#[test]
fn a_failed_file_recovery_leaves_the_active_chat_and_gives_up_both_leases() {
    let (_sandbox, host) = prepared();
    seed(&host, "b");
    write(
        &format!("{}/restore.json", checkpoint_dir(&host, "chat_b")),
        r#"{"version":2,"operations":[]}"#,
    );
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("the active chat"));
        let _ = resume_conversation(app, cx, "chat_b");
    });
    let active = active_id(&app).expect("the active chat stays");
    assert_ne!(active, "chat_b");
    assert_eq!(
        errors(&app),
        vec![(
            "error: Resume failed".to_string(),
            "Invalid recovery journal.".to_string()
        )]
    );
    assert!(locked(&host, &active), "the active chat keeps its lock");
    assert!(!locked(&host, "chat_b"), "the target's lock is given up");
    assert!(!locked(&host, "execution"));
    assert!(!app.state.recovery);
    assert!(!app.state.resume_loading.get());
    assert_eq!(*app.state.screen.get(), Screen::Main);
}

#[test]
fn an_interrupted_file_restore_is_rolled_back_before_the_resume_is_announced() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    let journal = format!("{}/restore.json", checkpoint_dir(&host, "chat_a"));
    write(&journal, r#"{"version":1,"operations":[]}"#);
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        let _ = resume_conversation(app, cx, "chat_a");
    });
    assert_eq!(active_id(&app).as_deref(), Some("chat_a"));
    assert!(
        !std::path::Path::new(&journal).exists(),
        "the journal is gone"
    );
    let found = notices(&app);
    assert_eq!(found[0].0, "File recovery");
    assert_eq!(found[0].1, "Rolled back an interrupted restoration.");
    assert_eq!(found[1].0, "Conversation resumed");
    assert_eq!(found.len(), 2, "{found:?}");
}

#[cfg(unix)]
#[test]
fn a_conversation_another_process_owns_is_not_opened() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    let _held = gaps_conversation::other_process_holds(
        &host,
        &gaps_conversation::workspace(&host),
        "chat_a",
    );
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        let _ = resume_conversation(app, cx, "chat_a");
    });
    assert_eq!(active_id(&app), None);
    let errors = errors(&app);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].0, "error: Resume failed");
    assert!(
        errors[0]
            .1
            .contains("is already open in another Ubume process")
            || errors[0].1.contains("process"),
        "{}",
        errors[0].1
    );
    assert!(!app.state.recovery);
    assert!(
        locked(&host, "chat_a"),
        "the other process's lock is untouched"
    );
}

#[cfg(unix)]
#[test]
fn a_workspace_another_process_works_in_refuses_the_file_recovery() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    let _held = gaps_conversation::other_process_holds(
        &host,
        &gaps_conversation::workspace(&host),
        "execution",
    );
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        let _ = resume_conversation(app, cx, "chat_a");
    });
    assert_eq!(active_id(&app), None);
    let errors = errors(&app);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].0, "error: Resume failed");
    assert!(
        !locked(&host, "chat_a"),
        "the lease taken for the target is given up: {errors:?}"
    );
    assert!(
        locked(&host, "execution"),
        "the other process's lease stays"
    );
    assert!(!app.state.recovery);
}

#[test]
fn a_resume_that_waits_for_a_stopping_run_is_canceled_without_a_trace() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        let stopping: Later<ubume_cli::app::App, ()> = Later::new();
        app.state.stopping = stopping.clone();
        let _ = resume_conversation(app, cx, "chat_a");
        assert!(app.state.recovery);
        cancel_resume(app, cx);
        cx.set_timeout(Duration::from_millis(50), move |_, cx| {
            // The run stops after the user gave up waiting.
            stopping.settle(cx, ());
        });
        cx.set_timeout(Duration::from_millis(500), |_, cx| cx.exit(0));
    });
    assert_eq!(active_id(&app), None);
    assert!(!app.state.recovery);
    assert!(!app.state.resume_loading.get());
    assert!(errors(&app).is_empty(), "{:?}", notices(&app));
    assert!(!locked(&host, "chat_a"));
    assert_eq!(*app.state.screen.get(), Screen::Main);
}

/// Cancels the switch in the turn after it started its first thread of work, which is before
/// that thread's answer can be handled; says whether `resource` was locked at that moment.
fn cancel_while_working(
    cx: &mut ubume_cli::runtime::event_loop::Cx<ubume_cli::app::App>,
    resource: &'static str,
) -> std::rc::Rc<std::cell::Cell<bool>> {
    let seen = std::rc::Rc::new(std::cell::Cell::new(false));
    let probe = seen.clone();
    cx.next_turn(move |app, cx| {
        probe.set(locked(&app.services.host, resource));
        cancel_resume(app, cx);
    });
    seen
}

#[test]
fn a_resume_canceled_while_the_catalog_is_listed_says_nothing() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let seen = std::rc::Rc::new(std::cell::RefCell::new(None));
    let keep = seen.clone();
    run_app(&mut app, move |app, cx| {
        let _ = resume_conversation(app, cx, "chat_unknown");
        *keep.borrow_mut() = Some(cancel_while_working(cx, "chat_unknown"));
        cx.set_timeout(Duration::from_millis(500), |_, cx| cx.exit(0));
    });
    let seen = seen.borrow().clone().expect("armed");
    assert!(
        seen.get(),
        "the switch held the target's lease while it listed"
    );
    assert_eq!(active_id(&app), None);
    assert!(
        titles(&app).is_empty(),
        "a canceled switch reports nothing: {:?}",
        notices(&app)
    );
    assert!(!app.state.recovery);
    assert!(!locked(&host, "chat_unknown"), "the lease is given up");
}

#[cfg(unix)]
#[test]
fn a_resume_canceled_while_the_files_are_recovered_swaps_nothing() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    // The journal is a pipe, so the recovery waits in the middle of its work until the switch
    // has been canceled and the pipe is written.
    let journal = format!("{}/restore.json", checkpoint_dir(&host, "chat_a"));
    let folder = std::path::Path::new(&journal).parent().expect("a folder");
    std::fs::create_dir_all(folder).expect("created");
    let made = std::process::Command::new("mkfifo").arg(&journal).status();
    assert!(made.expect("mkfifo runs").success());
    let mut app = app(&host, &[]);
    let seen = std::rc::Rc::new(std::cell::Cell::new(false));
    let probe = seen.clone();
    run_app(&mut app, move |app, cx| {
        let _ = resume_conversation(app, cx, "chat_a");
        cx.next_turn(move |app, cx| {
            // The recovery holds the workspace's execution lease while it runs.
            probe.set(locked(&app.services.host, "execution"));
            cancel_resume(app, cx);
            std::fs::write(&journal, r#"{"version":1,"operations":[]}"#).expect("written");
        });
        cx.set_timeout(Duration::from_millis(500), |_, cx| cx.exit(0));
    });
    assert!(seen.get(), "the switch reached the recovery");
    assert_eq!(active_id(&app), None);
    assert!(!app.state.recovery);
    assert!(!locked(&host, "chat_a"));
    assert!(!locked(&host, "execution"));
    assert!(errors(&app).is_empty(), "{:?}", notices(&app));
    assert_eq!(notice(&app, "Conversation resumed"), None);
}

// ─── A cold Local server ─────────────────────────────────────────────────────────────────

use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;
use ubume_testkit::{LoopbackResponse, LoopbackServer};

fn local_server() -> LoopbackServer {
    LoopbackServer::start(|request| {
        assert_ne!(
            request.method, "POST",
            "restoring a session never submits inference"
        );
        if request.path.contains("/api/v1/") {
            LoopbackResponse::json(
                200,
                &ubume_json::json!({"models": [{
                    "type": "llm",
                    "key": "fixture",
                    "capabilities": {"trained_for_tool_use": false},
                    "loaded_instances": [{"id": "fixture", "config": {"context_length": 8192}}]
                }]}),
            )
        } else {
            LoopbackResponse::json(200, &ubume_json::json!({"data": [{"id": "fixture"}]}))
        }
    })
}

/// A home whose saved route is a Local LM Studio at `base`, with a chat saved on it.
fn local_home(base: &str) -> (ubume_testkit::IsolatedEnv, ubume_core::Host) {
    let (sandbox, host) = prepared();
    write(
        &get_provider_workspace_config_file(&host, &gaps_conversation::workspace(&host), false),
        &format!(
            r#"{{"activeRoute":{{"providerId":"local","modelId":"fixture","backendKind":"local-openai-compatible","localBackend":"lm-studio"}},"providers":{{"local":{{"localBackend":"lm-studio","baseUrl":"{base}/v1","currentModel":"fixture","interactionMode":"chat"}}}}}}"#
        ),
    );
    let mut record = seed(&host, "loc");
    record.metadata.provider_id = Some("local".to_string());
    record.metadata.model_id = "fixture".to_string();
    record.metadata.backend_kind = Some("local-openai-compatible".to_string());
    record.metadata.local_backend =
        Some(ubume_core::provider_launcher::types::LocalBackendId::LmStudio);
    gaps_conversation::store(&host, "loc")
        .save(&record)
        .expect("saved");
    (sandbox, host)
}

#[test]
fn a_cold_local_chat_waits_for_the_server_before_its_route_is_judged() {
    let server = local_server();
    let (_sandbox, host) = local_home(server.url());
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        let _ = resume_conversation(app, cx, "chat_loc");
    });
    assert_eq!(active_id(&app).as_deref(), Some("chat_loc"));
    assert_eq!(app.state.route_choice_required, None, "{:?}", notices(&app));
    assert!(titles(&app).contains(&"Conversation resumed".to_string()));
    assert!(!titles(&app).contains(&"Original route unavailable".to_string()));
    assert!(!server.requests().is_empty(), "the server was asked");
}

#[test]
fn a_local_chat_whose_server_is_gone_opens_for_viewing_only() {
    // Nothing listens at this address.
    let (_sandbox, host) = local_home("http://127.0.0.1:9");
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        let _ = resume_conversation(app, cx, "chat_loc");
    });
    assert_eq!(active_id(&app).as_deref(), Some("chat_loc"));
    assert!(app.state.route_choice_required.is_some());
    let message = notice(&app, "Original route unavailable").expect("said so");
    assert!(
        message.ends_with(" History has been restored for viewing."),
        "{message}"
    );
}

#[test]
fn a_resume_canceled_while_the_local_server_is_checked_swaps_nothing() {
    let server = local_server();
    let (_sandbox, host) = local_home(server.url());
    // A canceled switch must not touch the files either: an unfinished restore stays as it is.
    let journal = format!("{}/restore.json", checkpoint_dir(&host, "chat_loc"));
    write(&journal, r#"{"version":1,"operations":[]}"#);
    let mut app = app(&host, &[]);
    let seen = std::rc::Rc::new(std::cell::RefCell::new(None));
    let keep = seen.clone();
    run_app(&mut app, move |app, cx| {
        let _ = resume_conversation(app, cx, "chat_loc");
        // The recovery has not started: only the target's lease is held.
        *keep.borrow_mut() = Some(cancel_while_working(cx, "chat_loc"));
        cx.set_timeout(Duration::from_millis(500), |_, cx| cx.exit(0));
    });
    let seen = seen.borrow().clone().expect("armed");
    assert!(seen.get());
    assert_eq!(active_id(&app), None);
    assert!(!app.state.recovery);
    assert!(!locked(&host, "chat_loc"));
    assert!(!locked(&host, "execution"));
    assert!(titles(&app).is_empty(), "{:?}", notices(&app));
    assert!(!app.state.resume_loading.get());
    assert!(
        std::path::Path::new(&journal).exists(),
        "the recovery never ran for a canceled switch"
    );
}
