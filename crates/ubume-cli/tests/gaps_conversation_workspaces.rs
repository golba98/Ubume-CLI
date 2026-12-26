//! Conversations of other workspaces: finding a chat's moved folder, copying the chat there,
//! and handing over to a new process.

mod app_support;
mod gaps_conversation;

use std::fs;

use app_support::{app, prepared, run_app, run_app_shown};
use gaps_conversation::{
    active_id, locked, locked_in, notice, notices, on_screen, seed_in, titles, user, workspace,
};
use ubume_cli::app::App;
use ubume_cli::app::conversation::use_active_conversation::append_conversation_message;
use ubume_cli::app::conversation::use_resume_flows::{
    handle_workspace_relaunch, locate_saved_workspace, select_resume_session,
};
use ubume_core::Host;
use ubume_core::session::session_catalog::{
    SessionCatalogOptions, SessionScope, SessionSummary, list_session_catalog,
};
use ubume_core::session::types::Screen;

/// A folder of this test's sandbox.
fn folder(host: &Host, name: &str) -> String {
    let root = std::path::Path::new(&host.home)
        .parent()
        .expect("the sandbox")
        .join(name);
    fs::create_dir_all(&root).expect("created");
    fs::canonicalize(&root)
        .expect("resolved")
        .to_string_lossy()
        .into_owned()
}

/// The catalog entry of chat `chat_<suffix>` saved in `root`.
fn summary_of(host: &Host, suffix: &str) -> SessionSummary {
    let catalog = list_session_catalog(
        host,
        &workspace(host),
        SessionScope::All,
        &SessionCatalogOptions {
            sources: Some(Vec::new()),
            ..SessionCatalogOptions::default()
        },
    );
    catalog
        .sessions
        .into_iter()
        .find(|entry| entry.title == format!("TITLE_{}", suffix.to_uppercase()))
        .expect("listed")
}

fn show_saved(app: &mut App, session: SessionSummary) {
    app.state.saved_viewer_session.replace(Some(session));
    app.state.screen.set(Screen::SavedSessionViewer);
}

#[test]
fn naming_a_folder_that_does_not_exist_is_refused_with_the_systems_words() {
    let (_sandbox, host) = prepared();
    let gone = folder(&host, "gone");
    seed_in(&host, &gone, "m");
    let mut app = app(&host, &[]);
    let session = summary_of(&host, "m");
    fs::remove_dir_all(&gone).expect("removed");
    let missing = format!("{}/not-here", folder(&host, "elsewhere"));
    let asked = missing.clone();
    run_app(&mut app, move |app, cx| {
        show_saved(app, session);
        cx.next_turn(move |app, cx| locate_saved_workspace(app, cx, &asked));
    });
    assert_eq!(
        app.state.relocation_error.get().as_deref(),
        Some(format!("ENOENT: no such file or directory, lstat '{missing}'").as_str())
    );
    assert_eq!(*app.state.relocation_target.get(), None);
}

#[test]
fn naming_a_file_is_refused() {
    let (_sandbox, host) = prepared();
    let gone = folder(&host, "gone");
    seed_in(&host, &gone, "m");
    let session = summary_of(&host, "m");
    fs::remove_dir_all(&gone).expect("removed");
    let file = format!("{}/plain.txt", folder(&host, "elsewhere"));
    fs::write(&file, "x").expect("written");
    let mut app = app(&host, &[]);
    run_app(&mut app, move |app, cx| {
        show_saved(app, session);
        cx.next_turn(move |app, cx| locate_saved_workspace(app, cx, &file));
    });
    assert_eq!(
        app.state.relocation_error.get().as_deref(),
        Some("Select an existing directory.")
    );
    assert_eq!(*app.state.relocation_target.get(), None);
}

#[test]
fn a_new_folder_waits_for_the_word_relocate_and_then_the_chat_is_copied_and_opened() {
    let (_sandbox, host) = prepared();
    let gone = folder(&host, "gone");
    seed_in(&host, &gone, "m");
    let session = summary_of(&host, "m");
    fs::remove_dir_all(&gone).expect("removed");
    // The folder the application itself works in, so that the copy opens here.
    let here = folder(&host, "project");
    assert_eq!(
        here,
        fs::canonicalize(workspace(&host))
            .unwrap()
            .to_string_lossy()
    );
    let mut app = app(&host, &[]);
    let target = here.clone();
    let here_again = here.clone();
    let still = here.clone();
    run_app_shown(&mut app, move |app, cx| {
        show_saved(app, session);
        cx.next_turn(move |app, cx| {
            locate_saved_workspace(app, cx, &target);
            cx.next_turn(move |app, cx| {
                assert_eq!(
                    app.state.relocation_target.get().as_deref(),
                    Some(here_again.as_str())
                );
                assert_eq!(*app.state.relocation_error.get(), None);
                locate_saved_workspace(app, cx, "relocate");
                cx.next_turn(move |app, cx| {
                    assert_eq!(
                        app.state.relocation_error.get().as_deref(),
                        Some("Type RELOCATE to confirm, or Escape to cancel.")
                    );
                    assert_eq!(
                        app.state.relocation_target.get().as_deref(),
                        Some(still.as_str())
                    );
                    locate_saved_workspace(app, cx, "  RELOCATE \n");
                });
            });
        });
    });
    let opened = active_id(&app).expect("the copy is open");
    assert_ne!(opened, "chat_m", "a copy, not the original");
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert!(
        titles(&app).contains(&"Conversation resumed".to_string()),
        "{:?}",
        notices(&app)
    );
    assert_eq!(*app.state.relocation_error.get(), None);
    assert!(!app.state.recovery);
}

#[test]
fn naming_the_folder_of_a_chat_that_belongs_to_another_workspace_starts_a_new_process_there() {
    let (_sandbox, host) = prepared();
    let moved = folder(&host, "moved");
    seed_in(&host, &moved, "m");
    let session = summary_of(&host, "m");
    // The folder is gone from the list's point of view when the viewer shows it, and back when
    // the user names it: the same folder, so the chat opens without asking for RELOCATE.
    let here = folder(&host, "project");
    let mut app = app(&host, &[]);
    let target = moved.clone();
    run_app(&mut app, move |app, cx| {
        show_saved(app, session);
        cx.next_turn(move |app, cx| locate_saved_workspace(app, cx, &target));
    });
    // Another workspace than the application's: the chat is opened by a new process.
    assert_ne!(moved, here);
    let handoff = app.handoff.as_ref().expect("a hand-over to a new process");
    assert_eq!(handoff.plan.target_workspace_root, moved);
    assert_eq!(*app.state.relocation_target.get(), None);
    assert_eq!(*app.state.relocation_error.get(), None);
}

// ─── The picker's choices ────────────────────────────────────────────────────────────────

#[test]
fn a_chat_whose_folder_is_gone_opens_for_reading_only() {
    let (_sandbox, host) = prepared();
    let gone = folder(&host, "gone");
    seed_in(&host, &gone, "m");
    let session = summary_of(&host, "m");
    fs::remove_dir_all(&gone).expect("removed");
    let mut app = app(&host, &[]);
    run_app(&mut app, move |app, cx| {
        select_resume_session(app, cx, session)
    });
    assert_eq!(*app.state.screen.get(), Screen::SavedSessionViewer);
    assert!(app.state.saved_viewer_session.get().is_some());
    assert!(app.handoff.is_none());
    assert_eq!(active_id(&app), None);
}

#[test]
fn a_chat_of_another_workspace_starts_a_new_process_there() {
    let (_sandbox, host) = prepared();
    let other = folder(&host, "other");
    seed_in(&host, &other, "m");
    let session = summary_of(&host, "m");
    let mut app = app(&host, &[]);
    let (exit, grid) = run_app_shown(&mut app, move |app, cx| {
        append_conversation_message(app, cx, user("leaving for another folder"));
        select_resume_session(app, cx, session);
    });
    let handoff = app.handoff.as_ref().expect("a hand-over");
    assert_eq!(handoff.plan.target_workspace_root, other);
    assert_eq!(handoff.plan.cwd, other);
    assert_eq!(format!("{exit:?}"), "Code(0)");
    assert!(
        handoff.plan.args.iter().any(|arg| arg == "chat_m"),
        "{:?}",
        handoff.plan.args
    );
    assert_eq!(
        handoff.plan.env.get("CODEX_WORKSPACE_ROOT"),
        Some(other.as_str())
    );
    assert_eq!(
        handoff.return_resume_id.as_deref(),
        active_id(&app).as_deref()
    );
    assert_eq!(
        notice(&app, "Opening saved workspace").as_deref(),
        Some(other.as_str())
    );
    // The reference leaves before it draws again (measured: `relaunch_differential.rs`).
    assert!(
        !on_screen(&grid, "Opening saved workspace"),
        "{:?}",
        grid.text()
    );
    // What was open is saved and let go before the new process starts.
    let id = active_id(&app).expect("a chat");
    assert!(!locked(&host, &id));
    assert!(!locked(&host, "execution"));
    assert_eq!(
        gaps_conversation::load(&host, &id)
            .expect("saved")
            .messages
            .len(),
        1
    );
    assert!(
        app.state.recovery,
        "nothing may start while the hand-over runs"
    );
}

#[test]
fn a_relaunch_that_cannot_prepare_says_so_and_changes_nothing() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let missing = format!("{}/nowhere", folder(&host, "elsewhere"));
    run_app(&mut app, move |app, cx| {
        handle_workspace_relaunch(app, cx, &missing);
    });
    assert!(app.handoff.is_none());
    assert!(!app.state.recovery);
    assert_eq!(*app.state.screen.get(), Screen::Main);
    let found = notices(&app);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "error: Workspace unavailable");
}

#[test]
fn a_relaunch_is_refused_while_something_runs() {
    let (_sandbox, host) = prepared();
    let other = folder(&host, "other");
    let mut app = app(&host, &[]);
    run_app(&mut app, move |app, cx| {
        app.state.active_run_id = Some(4);
        handle_workspace_relaunch(app, cx, &other);
    });
    assert!(app.handoff.is_none());
    assert_eq!(
        notices(&app),
        vec![(
            "Resume unavailable".to_string(),
            "Stop the active operation before switching workspaces.".to_string()
        )]
    );
    let _ = locked_in;
}

#[test]
fn a_relaunch_stops_when_the_chat_cannot_be_saved_and_everything_stays_held() {
    let (_sandbox, host) = prepared();
    let other = folder(&host, "other");
    let mut app = app(&host, &[]);
    let inner = host.clone();
    run_app(&mut app, move |app, cx| {
        append_conversation_message(app, cx, user("cannot be saved now"));
        let id = active_id(app).expect("a chat");
        gaps_conversation::break_saving(&inner, &id);
        handle_workspace_relaunch(app, cx, &other);
    });
    assert!(app.handoff.is_none());
    assert!(!app.state.recovery, "the guard is given up on a failure");
    assert_eq!(*app.state.screen.get(), Screen::Main);
    let error = notice(&app, "error: Workspace resume failed").expect("said so");
    assert!(
        error.starts_with("Current chat could not be saved: "),
        "{error}"
    );
}
