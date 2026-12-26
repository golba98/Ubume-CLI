//! Start-up notices, the delays of saving, a save that fails and works again, creating a
//! conversation, and what happens when the application ends or the Local harness cannot
//! close a session.

mod app_support;
mod gaps_conversation;

use std::fs;
use std::time::Duration;

use app_support::{app, prepared, run_app};
use gaps_conversation::{active_id, break_saving, load, locked, notices, store, user, workspace};
use ubume_cli::app::App;
use ubume_cli::app::conversation::use_active_conversation::append_conversation_message;
use ubume_cli::app::conversation::use_clear_conversation::handle_clear;
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceMigrationNotice};
use ubume_core::session::app_session::SessionAction;

// ─── Start-up notices ────────────────────────────────────────────────────────────────────

fn project_file(host: &ubume_core::Host, relative: &str) -> String {
    format!("{}/{relative}", workspace(host))
}

#[test]
fn project_instructions_that_load_say_nothing() {
    let (_sandbox, host) = prepared();
    app_support::write(&project_file(&host, "AGENTS.md"), "  Be careful.  \n");
    let mut app = app(&host, &[]);
    run_app(&mut app, |_, cx| cx.exit(0));
    assert!(notices(&app).is_empty(), "{:?}", notices(&app));
}

#[test]
fn project_instructions_that_cannot_be_read_are_reported_once() {
    let (_sandbox, host) = prepared();
    // A folder where the file should be: it exists, and it is refused.
    fs::create_dir_all(project_file(&host, "AGENTS.md")).expect("created");
    let mut app = app(&host, &[]);
    run_app(&mut app, |_, cx| {
        // Plenty of frames and timer ticks: the notice must not repeat.
        cx.set_timeout(Duration::from_millis(1500), |_, cx| cx.exit(0));
    });
    assert_eq!(
        notices(&app),
        vec![(
            "error: Project instructions".to_string(),
            format!(
                "Could not read {}: Project instruction path must be a regular file.",
                project_file(&host, "AGENTS.md")
            )
        )]
    );
}

#[test]
fn a_blank_file_falls_through_to_the_next_one_and_an_unreadable_one_only_counts_when_nothing_loads()
{
    let (_sandbox, host) = prepared();
    app_support::write(&project_file(&host, "AGENTS.md"), "  \n\t\n");
    app_support::write(&project_file(&host, ".codex/AGENTS.md"), "Second.");
    let mut loaded = app(&host, &[]);
    run_app(&mut loaded, |_, cx| cx.exit(0));
    assert!(notices(&loaded).is_empty());

    fs::remove_file(project_file(&host, ".codex/AGENTS.md")).expect("removed");
    fs::remove_file(project_file(&host, "AGENTS.md")).expect("removed");
    fs::create_dir_all(project_file(&host, "AGENTS.md")).expect("created");
    app_support::write(&project_file(&host, ".codex/AGENTS.md"), "Second.");
    let mut fell_through = app(&host, &[]);
    run_app(&mut fell_through, |_, cx| cx.exit(0));
    assert!(
        notices(&fell_through).is_empty(),
        "an unreadable file is not reported when another loads: {:?}",
        notices(&fell_through)
    );
}

fn migration(app: &mut App) {
    app.state.provider_workspace_config.update(|config| {
        let mut next = config.clone();
        next.migration_notice = Some(ProviderWorkspaceMigrationNotice {
            deprecated_provider_id: "google".to_string(),
            reverted_provider_id: ProviderId::Openai,
        });
        next
    });
}

#[test]
fn a_migration_found_after_start_up_is_announced_once() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        migration(app);
        cx.set_timeout(Duration::from_millis(50), |app, _| {
            // A second change to the same notice announces nothing more.
            migration(app);
        });
        cx.set_timeout(Duration::from_millis(500), |_, cx| cx.exit(0));
    });
    let found = notices(&app);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "Provider migrated");
    assert!(
        found[0].1.ends_with("Reverted to OpenAI."),
        "{}",
        found[0].1
    );
    assert!(app.state.provider_migration_notice_shown);
}

// ─── Saving ──────────────────────────────────────────────────────────────────────────────

fn saved_draft(host: &ubume_core::Host, id: &str) -> Option<String> {
    load(host, id)
        .and_then(|record| record.session)
        .map(|session| session.draft)
}

fn type_text(app: &mut App, value: &str) {
    app.dispatch(SessionAction::SetInput {
        value: value.to_string(),
        cursor: None,
    });
}

#[test]
fn a_save_that_fails_and_then_works_announces_the_failure_once() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let inner = host.clone();
    run_app(&mut app, move |app, cx| {
        append_conversation_message(app, cx, user("first"));
        let id = active_id(app).expect("a chat");
        break_saving(&inner, &id);
        // Three autosaves fail the same way: one notice.
        type_text(app, "a");
        cx.set_timeout(Duration::from_millis(400), |app, _| type_text(app, "ab"));
        cx.set_timeout(Duration::from_millis(900), |app, _| type_text(app, "abc"));
        let (fix, id_fix) = (inner.clone(), id.clone());
        cx.set_timeout(Duration::from_millis(1400), move |_, _| {
            fs::remove_file(gaps_conversation::conversation_dir(&fix, &id_fix))
                .expect("the disk comes back");
        });
        cx.set_timeout(Duration::from_millis(2000), |_, cx| cx.exit(0));
    });
    let errors: Vec<_> = notices(&app)
        .into_iter()
        .filter(|(title, _)| title == "error: Session save failed")
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(
        app.state.last_save_error, None,
        "forgotten once a save works"
    );
    let id = active_id(&app).expect("a chat");
    assert_eq!(saved_draft(&host, &id).as_deref(), Some("abc"));
}

#[test]
fn a_conversation_that_cannot_be_created_is_reported_and_nothing_is_kept() {
    let (_sandbox, host) = prepared();
    // A file where the conversations' folder belongs.
    let root = store(&host, "x").root_dir().to_string();
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(std::path::Path::new(&root).parent().expect("a parent")).expect("created");
    fs::write(&root, "not a folder").expect("written");
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("first"));
        cx.exit(0);
    });
    assert_eq!(active_id(&app), None);
    let found = notices(&app);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "error: Session save failed");
    assert!(
        found[0].1.starts_with("EEXIST") || found[0].1.starts_with("ENOTDIR"),
        "{}",
        found[0].1
    );
}

#[test]
fn clear_gives_up_the_conversation_lock_and_leaves_the_chat_on_disk() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("kept"));
        handle_clear(app, cx);
    });
    assert_eq!(active_id(&app), None);
    let listed = store(&host, "x").list();
    assert_eq!(listed.len(), 1);
    assert!(!locked(&host, &listed[0].metadata.id));
}
