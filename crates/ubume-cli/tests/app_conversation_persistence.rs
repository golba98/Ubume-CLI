//! Saving the active conversation: what is saved, when, and what happens when saving fails.
//! Every rule reads the file afterwards.

mod app_conversation;
mod app_support;

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use app_conversation::{load, notices, snapshot_text, store, user, workspace};
use app_support::{app, host, prepared, run_app};
use ubume_cli::app::App;
use ubume_cli::app::conversation::conversation_persistence::{
    SaveOptions, build_workbench_snapshot, save_conversation_record,
};
use ubume_cli::app::conversation::use_active_conversation::{
    RunResponse, append_conversation_message, persist_run_conversation_message,
    save_active_conversation, save_workbench,
};
use ubume_cli::app::state::app_state::RunCapture;
use ubume_core::clock::Clock;
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::persisted_response::PersistedRunStatus;
use ubume_core::workspace::conversation_store::{ConversationStore, ConversationStoreOptions};
use ubume_core::workspace::ownership::inspect_ownership;
use ubume_testkit::IsolatedEnv;

/// The folder a conversation is saved in.
fn conversation_dir(host: &ubume_core::Host, id: &str) -> std::path::PathBuf {
    let path = store(host, "unused").location(id).expect("a location");
    let snapshot = std::path::PathBuf::from(path);
    snapshot.parent().expect("a folder").to_path_buf()
}

fn active_id(app: &App) -> String {
    app.state
        .active_conversation
        .as_ref()
        .expect("a conversation")
        .metadata
        .id
        .clone()
}

#[test]
fn the_first_message_creates_the_conversation_and_the_file_is_what_the_store_writes() {
    let (sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("hello there"));
        cx.exit(0);
    });
    let id = active_id(&app);
    let saved = snapshot_text(&host, &id);

    // The same record, saved by a store of its own, gives the same bytes.
    let twin = sandbox.root().join("twin");
    let suffix = id.trim_start_matches("chat_").to_string();
    let mut twin_store = ConversationStore::new(
        &host,
        &workspace(&host),
        ConversationStoreOptions {
            root_dir: Some(twin.display().to_string()),
            id_factory: Some(Box::new(move || suffix.clone())),
            clock: Some(Arc::new(app_support::start_time()) as Arc<dyn Clock>),
            ..ConversationStoreOptions::default()
        },
    );
    let mut expected = twin_store
        .create_conversation(
            ubume_core::workspace::conversation_store::ConversationRoute {
                provider_id: Some("anthropic".to_string()),
                model_id: "opus".to_string(),
                backend_kind: Some("claude-code-auth".to_string()),
                reasoning: Some("high".to_string()),
                local_backend: None,
            },
        )
        .expect("created");
    expected.messages = vec![user("hello there")];
    expected.session = Some(build_workbench_snapshot(&app));
    twin_store.save(&expected).expect("saved");
    let twin_text = fs::read_to_string(twin.join(&id).join("snapshot.json")).expect("twin");
    assert_eq!(saved, twin_text);
    assert_eq!(
        load(&host, &id).expect("loads").messages,
        vec![user("hello there")]
    );
}

#[test]
fn a_draft_alone_never_becomes_a_conversation() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, _| {
        app.dispatch(SessionAction::SetInput {
            value: "unsent words".to_string(),
            cursor: None,
        });
    });
    assert!(app.state.active_conversation.is_none());
    assert!(store(&host, "x").list().is_empty());
}

/// The saved draft of `id`.
fn saved_draft(host: &ubume_core::Host, id: &str) -> Option<String> {
    load(host, id)?.session.map(|session| session.draft)
}

#[test]
fn a_change_saves_after_300_ms_and_a_newer_change_restarts_the_wait() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (seen_in, log_in) = (seen.clone(), log.clone());
    run_app(&mut app, move |app, cx| {
        append_conversation_message(app, cx, user("first"));
        let id = active_id(app);
        let type_text = |text: &'static str| {
            move |app: &mut App, _: &mut _| {
                app.dispatch(SessionAction::SetInput {
                    value: text.to_string(),
                    cursor: None,
                });
            }
        };
        cx.set_timeout(Duration::from_millis(1000), type_text("a"));
        cx.set_timeout(Duration::from_millis(1250), type_text("ab"));
        for (at, label) in [
            (1100, "100ms"),
            (1290, "after the newer change"),
            (1400, "400ms"),
        ] {
            let (id, log, host) = (id.clone(), log_in.clone(), app.services.host.clone());
            cx.set_timeout(Duration::from_millis(at), move |_, _| {
                log.lock()
                    .expect("log")
                    .push((label, saved_draft(&host, &id)));
            });
        }
        let (id, log, host) = (id, log_in.clone(), app.services.host.clone());
        cx.set_timeout(Duration::from_millis(1600), move |_, _| {
            log.lock()
                .expect("log")
                .push(("1600ms", saved_draft(&host, &id)));
        });
        seen_in.borrow_mut().push(());
    });
    let log = log.lock().expect("log").clone();
    let draft = |text: &str| Some(text.to_string());
    assert_eq!(
        log,
        vec![
            ("100ms", draft("")),
            ("after the newer change", draft("")),
            ("400ms", draft("")),
            ("1600ms", draft("ab")),
        ]
    );
}

#[test]
fn the_conversation_is_saved_every_second_while_busy_and_once_when_it_stops() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log_in = log.clone();
    run_app(&mut app, move |app, cx| {
        append_conversation_message(app, cx, user("work"));
        let id = active_id(app);
        app.dispatch(SessionAction::UiAction(
            ubume_core::session::chat_lifecycle::UiStateAction::PromptRunStarted { turn_id: 1 },
        ));
        for at in [1500, 2500, 3500] {
            let (id, log, host) = (id.clone(), log_in.clone(), app.services.host.clone());
            cx.set_timeout(Duration::from_millis(at), move |_, _| {
                let updated = load(&host, &id).expect("saved").metadata.updated_at;
                log.lock().expect("log").push((at, updated));
            });
        }
        cx.set_timeout(Duration::from_millis(3000), |app, _| {
            app.dispatch(SessionAction::UiAction(
                ubume_core::session::chat_lifecycle::UiStateAction::RunCompleted { turn_id: 1 },
            ));
        });
        cx.set_timeout(Duration::from_millis(4000), |_, cx| cx.exit(0));
    });
    let log = log.lock().expect("log").clone();
    let stamps: Vec<&str> = log.iter().map(|(_, stamp)| stamp.as_str()).collect();
    // The runs of the interval at 1000 ms and 2000 ms, then the save when the run stopped.
    assert_eq!(
        stamps,
        [
            "2025-12-06T05:46:41.000Z",
            "2025-12-06T05:46:42.000Z",
            "2025-12-06T05:46:43.000Z"
        ]
    );
}

#[test]
fn a_resumed_chat_keeps_its_saved_route_and_a_new_one_follows_the_active_route() {
    let (_sandbox, host) = prepared();
    app_conversation::seed(&host, "a");
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("new chat"));
        save_workbench(app, cx);
        cx.exit(0);
    });
    let id = active_id(&app);
    let saved = load(&host, &id).expect("saved").metadata;
    assert_eq!(saved.provider_id.as_deref(), Some("anthropic"));
    assert_eq!(saved.reasoning.as_deref(), Some("high"));

    // A conversation resumed with its own route keeps it, whatever route is active.
    let mut other = app_conversation::load(&host, "chat_a").expect("seeded");
    other.messages.push(user("more"));
    app.state.active_conversation = Some(other);
    app.state.preserve_saved_route = true;
    save_active_conversation(&mut app);
    let kept = load(&host, "chat_a").expect("saved").metadata;
    assert_eq!(kept.provider_id.as_deref(), Some("openai"));
    assert_eq!(kept.model_id, "gpt-5.4");
    app.state.preserve_saved_route = false;
    save_active_conversation(&mut app);
    let followed = load(&host, "chat_a").expect("saved").metadata;
    assert_eq!(followed.provider_id.as_deref(), Some("anthropic"));
    assert_eq!(followed.reasoning.as_deref(), Some("high"));
}

fn capture_of(run_id: i64, text: &str) -> RunCapture {
    RunCapture {
        run_id,
        text: text.to_string(),
        ..RunCapture::default()
    }
}

#[test]
fn the_reply_of_a_finished_run_is_saved_and_its_capture_released() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("question"));
        app.state.active_run_capture = Some(capture_of(7, "streamed"));
        // A reply of another run leaves this run's capture alone.
        persist_run_conversation_message(
            app,
            cx,
            8,
            PersistedRunStatus::Completed,
            RunResponse::default(),
        );
        assert_eq!(
            app.state.active_run_capture.as_ref().map(|c| c.run_id),
            Some(7)
        );
        persist_run_conversation_message(
            app,
            cx,
            7,
            PersistedRunStatus::Completed,
            RunResponse {
                rendered: Some("the answer".to_string()),
                ..RunResponse::default()
            },
        );
        assert!(app.state.active_run_capture.is_none());
        app.state.active_run_capture = Some(capture_of(9, "partial words"));
        persist_run_conversation_message(
            app,
            cx,
            9,
            PersistedRunStatus::Failed,
            RunResponse {
                error: Some("boom\nsecond".to_string()),
                ..RunResponse::default()
            },
        );
        cx.exit(0);
    });
    let id = active_id(&app);
    let contents: Vec<String> = load(&host, &id)
        .expect("saved")
        .messages
        .into_iter()
        .map(|message| message.content)
        .collect();
    assert_eq!(contents[0], "question");
    assert_eq!(contents[1], "the answer");
    assert!(
        contents[2].contains("[Run failed: boom]"),
        "{}",
        contents[2]
    );
    assert_eq!(contents.len(), 3);
}

/// Makes saving `id` fail: a file stands where its folder should be.
fn break_saving(host: &ubume_core::Host, id: &str) {
    let folder = conversation_dir(host, id);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(folder.parent().expect("a parent")).expect("created");
    fs::write(&folder, "a file where the folder should be").expect("written");
}

fn error_notices(app: &App) -> Vec<(String, String)> {
    notices(app)
        .into_iter()
        .filter(|(title, _)| title.starts_with("error: "))
        .collect()
}

#[test]
fn a_failed_save_of_the_active_conversation_is_remembered_and_forgotten_when_a_save_works() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("one"));
        cx.exit(0);
    });
    let id = active_id(&app);
    assert_eq!(app.state.last_save_error, None);
    break_saving(&host, &id);
    save_active_conversation(&mut app);
    let first = error_notices(&app);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].0, "error: Session save failed");
    let message = app.state.last_save_error.clone().expect("remembered");
    assert_eq!(first[0].1, message);
    assert!(
        message.starts_with("EEXIST: file already exists, mkdir"),
        "{message}"
    );
    // The disk comes back: the next save works, and the failure is forgotten.
    fs::remove_file(conversation_dir(&host, &id)).expect("removed");
    save_active_conversation(&mut app);
    assert_eq!(app.state.last_save_error, None);
    assert!(load(&host, &id).is_some());
}

/// A conversation whose saving fails, and its record.
fn failing(
    host: &ubume_core::Host,
) -> (
    App,
    ubume_core::workspace::conversation_store::ConversationRecord,
) {
    let mut app = app(host, &[]);
    run_app(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("one"));
        cx.exit(0);
    });
    break_saving(host, &active_id(&app));
    let record = app.state.active_conversation.clone().expect("active");
    (app, record)
}

#[test]
fn a_failure_is_said_once_when_deduplicated_and_every_time_otherwise() {
    let (_sandbox, host) = prepared();
    let (mut app, record) = failing(&host);
    // Titles differ so that the transcript does not fold the notices itself.
    let titled = |title: &'static str, deduplicate: bool| SaveOptions {
        title,
        deduplicate,
        remember_error: true,
        session_is_current: true,
        ..SaveOptions::default()
    };
    save_conversation_record(&mut app, record.clone(), titled("First", true));
    save_conversation_record(&mut app, record.clone(), titled("Second", true));
    assert_eq!(
        error_notices(&app).len(),
        1,
        "the same failure is not said again"
    );
    save_conversation_record(&mut app, record.clone(), titled("Third", false));
    assert_eq!(error_notices(&app).len(), 2, "without deduplicating it is");
    app.state.last_save_error = Some("another".to_string());
    save_conversation_record(&mut app, record, titled("Fourth", true));
    assert_eq!(
        error_notices(&app).len(),
        3,
        "a different earlier failure does not hide it"
    );
}

#[test]
fn a_failure_that_is_not_asked_to_be_remembered_is_not() {
    let (_sandbox, host) = prepared();
    let (mut app, record) = failing(&host);
    save_conversation_record(
        &mut app,
        record,
        SaveOptions {
            title: "Plain",
            ..SaveOptions::default()
        },
    );
    assert_eq!(error_notices(&app).len(), 1);
    assert_eq!(app.state.last_save_error, None);
}

#[test]
fn a_success_clears_a_remembered_failure_only_when_asked_to() {
    let (_sandbox, host) = prepared();
    let (mut app, record) = failing(&host);
    fs::remove_file(conversation_dir(&host, &record.metadata.id)).expect("removed");
    app.state.last_save_error = Some("earlier".to_string());
    let options = SaveOptions {
        title: "Plain",
        session_is_current: true,
        ..SaveOptions::default()
    };
    save_conversation_record(&mut app, record.clone(), options);
    assert_eq!(app.state.last_save_error.as_deref(), Some("earlier"));
    save_conversation_record(
        &mut app,
        record,
        SaveOptions {
            clear_on_success: true,
            ..options
        },
    );
    assert_eq!(app.state.last_save_error, None);
}

#[test]
fn a_record_that_is_not_current_gets_the_snapshot_of_the_workbench() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("one"));
        app.dispatch(SessionAction::SetInput {
            value: "typed since".to_string(),
            cursor: None,
        });
        cx.exit(0);
    });
    let id = active_id(&app);
    let mut record = app.state.active_conversation.clone().expect("active");
    record.session = None;
    save_conversation_record(
        &mut app,
        record,
        SaveOptions {
            title: "Plain",
            ..SaveOptions::default()
        },
    );
    assert_eq!(saved_draft(&host, &id).as_deref(), Some("typed since"));
}

#[test]
fn the_end_of_the_application_saves_and_gives_up_the_lock() {
    let sandbox = IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("last words"));
        app.dispatch(SessionAction::SetInput {
            value: "unsent".to_string(),
            cursor: None,
        });
        cx.exit(0);
    });
    let id = active_id(&app);
    // `ended` ran when the loop ended with the exit: the draft is saved and nothing is held.
    assert_eq!(saved_draft(&host, &id).as_deref(), Some("unsent"));
    let lock = inspect_ownership(&host, &workspace(&host), &id).expect("inspected");
    assert!(!lock.locked, "the conversation's lock is given up");
    // Ending without a conversation does nothing.
    let mut empty = app_support::app(&host, &[]);
    run_app(&mut empty, |_, cx| cx.exit(0));
    assert!(empty.state.active_conversation.is_none());
}

#[test]
fn the_conversation_is_locked_while_the_application_runs() {
    let sandbox = IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let held = Arc::new(std::sync::Mutex::new(None));
    let held_in = held.clone();
    run_app(&mut app, move |app, cx| {
        append_conversation_message(app, cx, user("hello"));
        let id = active_id(app);
        let lock = inspect_ownership(&app.services.host, &app.services.workspace_root, &id);
        *held_in.lock().expect("held") = Some(lock.expect("inspected").locked);
        cx.exit(0);
    });
    assert_eq!(*held.lock().expect("held"), Some(true));
    let id = active_id(&app);
    assert!(
        !inspect_ownership(&host, &workspace(&host), &id)
            .expect("i")
            .locked
    );
}

// ─── The final file checkpoint of a run ──────────────────────────────────────────────────

use ubume_cli::app::conversation::use_active_conversation::capture_final;
use ubume_cli::app::state::app_state::ActiveCheckpoint;
use ubume_cli::runtime::later::Later;
use ubume_core::workspace::checkpoints::{CheckpointStore, FileCheckpoint};
use ubume_core::workspace::ownership::acquire_ownership;

/// Starts a conversation with a run whose checkpoint is open, and its workspace lease held.
fn open_run(
    app: &mut App,
    cx: &mut ubume_cli::runtime::event_loop::Cx<App>,
    run_id: i64,
) -> Later<App, ()> {
    append_conversation_message(app, cx, user("go"));
    let host = Arc::clone(&app.services.host);
    let workspace = app.services.workspace_root.clone();
    let id = active_id(app);
    let store = CheckpointStore::new(&host, &workspace, &id, None)
        .expect("a store")
        .with_git(None);
    let checkpoint = FileCheckpoint {
        id: "cp-1".to_string(),
        turn_id: 1,
        message_count: 1,
        prompt: "go".to_string(),
        before: store.capture().expect("captured"),
        after: None,
        recovery_invalidated: None,
    };
    app.state.checkpoints.push(checkpoint.clone());
    app.state.active_checkpoint = Some(ActiveCheckpoint {
        run_id,
        checkpoint,
        store: Arc::new(store),
    });
    let lease = acquire_ownership(&host, &workspace, "execution", &*app.services.clock);
    app.state.workspace_lease = Some(lease.expect("leased"));
    let stopped = Later::new();
    app.state.process_stopped = stopped.clone();
    stopped
}

fn execution_locked(app: &App) -> bool {
    inspect_ownership(
        &app.services.host,
        &app.services.workspace_root,
        "execution",
    )
    .expect("inspected")
    .locked
}

#[test]
fn the_final_checkpoint_waits_for_the_process_then_saves_and_gives_up_the_lease() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let project = workspace(&host);
    fs::create_dir_all(&project).expect("created");
    fs::write(format!("{project}/notes.txt"), "before").expect("written");
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log_in = log.clone();
    run_app(&mut app, move |app, cx| {
        let stopped = open_run(app, cx, 5);
        app.state.deferred_route_close = Some("harness-1".to_string());
        capture_final(app, cx, 4);
        assert!(
            app.state.active_checkpoint.is_some(),
            "another run's call does nothing"
        );
        capture_final(app, cx, 5);
        assert!(app.state.active_checkpoint.is_none());
        assert!(
            app.state.workspace_lease.is_none(),
            "the lease is the capture's now"
        );
        let before_stop = app.state.stopping.clone();
        let project = app.services.workspace_root.clone();
        let log = log_in.clone();
        cx.set_timeout(Duration::from_millis(100), move |app, cx| {
            // The process has not stopped: nothing is captured, the lease is still held.
            let waiting = before_stop.value().is_none() && execution_locked(app);
            let untouched = app.state.checkpoints[0].after.is_none();
            log.lock().expect("log").push((waiting, untouched));
            fs::write(format!("{project}/notes.txt"), "after").expect("written");
            stopped.settle(cx, ());
        });
    });
    assert_eq!(*log.lock().expect("log"), vec![(true, true)]);
    assert!(app.state.stopping.value().is_some());
    assert!(!execution_locked(&app), "the run's lease is given up");
    assert_eq!(app.state.deferred_route_close, None);
    let saved = load(&host, &active_id(&app)).expect("saved");
    let after = saved.session.expect("a session").checkpoints[0]
        .after
        .clone()
        .expect("the files after the run");
    assert_eq!(after.files.len(), 1);
    assert!(after.files.contains_key("notes.txt"));
    assert_eq!(app.state.checkpoints[0].after.as_ref(), Some(&after));
}

#[test]
fn a_run_that_ends_after_another_conversation_was_opened_saves_its_own_conversation() {
    let (_sandbox, host) = prepared();
    app_conversation::seed(&host, "other");
    let mut app = app(&host, &[]);
    let project = workspace(&host);
    fs::create_dir_all(&project).expect("created");
    run_app(&mut app, move |app, cx| {
        let stopped = open_run(app, cx, 1);
        capture_final(app, cx, 1);
        cx.set_timeout(Duration::from_millis(50), move |app, cx| {
            // The user opened another conversation while the process was stopping.
            app.state.active_conversation =
                app_conversation::load(&app.services.host, "chat_other");
            app.state.preserve_saved_route = true;
            stopped.settle(cx, ());
        });
    });
    let other_before = app_conversation::snapshot_text(&host, "chat_other");
    // The run's own conversation has the files after the run; the other was not touched.
    let runs: Vec<_> = store(&host, "x")
        .list()
        .into_iter()
        .filter(|entry| entry.metadata.id != "chat_other")
        .collect();
    assert_eq!(runs.len(), 1);
    let own = load(&host, &runs[0].metadata.id).expect("saved");
    assert!(
        own.session.expect("a session").checkpoints[0]
            .after
            .is_some()
    );
    assert_eq!(
        app.state
            .active_conversation
            .as_ref()
            .map(|c| c.metadata.id.as_str()),
        Some("chat_other")
    );
    assert_eq!(
        app_conversation::snapshot_text(&host, "chat_other"),
        other_before
    );
    assert!(!execution_locked(&app));
}

#[test]
fn a_checkpoint_that_cannot_be_saved_is_reported_and_the_work_still_ends() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    fs::create_dir_all(workspace(&host)).expect("created");
    run_app(&mut app, move |app, cx| {
        let stopped = open_run(app, cx, 2);
        capture_final(app, cx, 2);
        let id = active_id(app);
        cx.set_timeout(Duration::from_millis(50), move |app, cx| {
            // Another conversation is on screen, and the run's own cannot be written.
            break_saving(&app.services.host, &id);
            app.state.active_conversation = None;
            stopped.settle(cx, ());
        });
    });
    assert!(titles(&app).contains(&"error: Checkpoint unavailable".to_string()));
    assert!(
        app.state.stopping.value().is_some(),
        "waiting for it never hangs"
    );
    assert!(!execution_locked(&app));
}

use app_conversation::titles;
