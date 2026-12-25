//! The Local harness session of a conversation that is left: closed after everything that is
//! stopping has stopped, never when the session is the one being opened, and what a failed
//! close does.

mod app_support;
mod gaps_conversation;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use app_support::{app, prepared, run_app};
use gaps_conversation::{active_id, locked, notices, seed, titles, user, workspace};
use ubume_cli::app::App;
use ubume_cli::app::conversation::use_active_conversation::{
    append_conversation_message, save_active_conversation,
};
use ubume_cli::app::conversation::use_clear_conversation::handle_clear;
use ubume_cli::app::conversation::use_resume_flows::{
    handle_workspace_relaunch, resume_conversation,
};
use ubume_cli::runtime::later::Later;
use ubume_core::cancel::CancelToken;
use ubume_core::provider_runtime::local_harness::messages::HarnessError;
use ubume_core::provider_runtime::local_harness::runtime::LocalHarnessRunner;
use ubume_core::provider_runtime::types::ProviderChatRequest;
use ubume_core::providers::types::SharedRunHandlers;
use ubume_core::workspace::conversation_store::LocalHarnessSessionMetadata;

/// A harness that only records which sessions it was asked to close.
struct Recording {
    closed: Mutex<Vec<String>>,
    fail: bool,
}

impl LocalHarnessRunner for Recording {
    fn run(
        &self,
        _request: ProviderChatRequest,
        _handlers: SharedRunHandlers,
        _cancel: &CancelToken,
    ) -> Result<String, HarnessError> {
        Err(HarnessError {
            message: "not used".to_string(),
            aborted: false,
        })
    }
    fn shutdown(&self) {}
    fn terminate(&self) {}
    fn close_session(&self, session_id: &str) -> Result<(), HarnessError> {
        self.closed
            .lock()
            .expect("closed")
            .push(session_id.to_string());
        if self.fail {
            Err(HarnessError {
                message: "session/close failed".to_string(),
                aborted: false,
            })
        } else {
            Ok(())
        }
    }
}

fn install(app: &App, fail: bool) -> Arc<Recording> {
    let runner = Arc::new(Recording {
        closed: Mutex::new(Vec::new()),
        fail,
    });
    app.services
        .registry
        .local_harness()
        .replace_runner(runner.clone());
    runner
}

fn session(id: &str) -> LocalHarnessSessionMetadata {
    LocalHarnessSessionMetadata {
        version: 1,
        session_id: id.to_string(),
        harness_version: "1".to_string(),
        route_fingerprint: "fingerprint".to_string(),
        through_message_count: 1,
        transcript_hash: "hash".to_string(),
        updated_at: "2026-01-01T00:00:00.000Z".to_string(),
    }
}

/// Starts a conversation that holds harness session `id`.
fn open_with_session(app: &mut App, cx: &mut ubume_cli::runtime::event_loop::Cx<App>, id: &str) {
    append_conversation_message(app, cx, user("hello"));
    if let Some(current) = app.state.active_conversation.as_mut() {
        current.metadata.local_harness_session = Some(session(id));
    }
    save_active_conversation(app);
}

fn closed(runner: &Recording) -> Vec<String> {
    runner.closed.lock().expect("closed").clone()
}

#[test]
fn a_cleared_conversations_session_is_closed_only_after_the_stopping_run_has_stopped() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let runner = install(&app, false);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let watched = Arc::clone(&runner);
    run_app(&mut app, move |app, cx| {
        open_with_session(app, cx, "sess-1");
        let stopping: Later<App, ()> = Later::new();
        app.state.stopping = stopping.clone();
        handle_clear(app, cx);
        let (early, late) = (Arc::clone(&watched), Arc::clone(&watched));
        let (log_a, log_b) = (Arc::clone(&log), Arc::clone(&log));
        cx.set_timeout(Duration::from_millis(100), move |_, _| {
            log_a
                .lock()
                .expect("log")
                .push(("while stopping", closed(&early)));
        });
        cx.set_timeout(Duration::from_millis(200), move |_, cx| {
            stopping.settle(cx, ())
        });
        cx.set_timeout(Duration::from_millis(600), move |_, _| {
            log_b.lock().expect("log").push(("after", closed(&late)));
        });
        cx.set_timeout(Duration::from_millis(900), |_, cx| cx.exit(0));
    });
    assert_eq!(
        *seen.lock().expect("log"),
        vec![
            ("while stopping", Vec::<String>::new()),
            ("after", vec!["sess-1".to_string()])
        ]
    );
    assert_eq!(active_id(&app), None);
}

#[test]
fn a_session_is_closed_when_another_conversation_replaces_it_and_not_when_it_is_the_same() {
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    let mut app = app(&host, &[]);
    let runner = install(&app, false);
    run_app(&mut app, |app, cx| {
        open_with_session(app, cx, "sess-old");
        let _ = resume_conversation(app, cx, "chat_a");
    });
    assert_eq!(active_id(&app).as_deref(), Some("chat_a"));
    assert_eq!(closed(&runner), vec!["sess-old".to_string()]);

    // Resuming the chat that already holds the session closes nothing.
    let (_sandbox, host) = prepared();
    let mut record = seed(&host, "b");
    record.metadata.local_harness_session = Some(session("sess-b"));
    gaps_conversation::store(&host, "b")
        .save(&record)
        .expect("saved");
    let mut app = app_support::app(&host, &[]);
    let runner = install(&app, false);
    run_app(&mut app, |app, cx| {
        let _ = resume_conversation(app, cx, "chat_b");
    });
    assert_eq!(active_id(&app).as_deref(), Some("chat_b"));
    assert!(closed(&runner).is_empty());
}

#[test]
fn a_session_that_cannot_be_closed_while_switching_does_not_stop_the_switch() {
    // The reference leaves the rejection unhandled there, which ends the application with
    // the failure on the error output (`DIVERGENCES.md`); here the failure is dropped, the
    // switch stands and whatever waits for the run to stop is released.
    let (_sandbox, host) = prepared();
    seed(&host, "a");
    let mut app = app(&host, &[]);
    let runner = install(&app, true);
    run_app(&mut app, |app, cx| {
        open_with_session(app, cx, "sess-old");
        let _ = resume_conversation(app, cx, "chat_a");
        cx.set_timeout(Duration::from_millis(500), |app, cx| {
            let stopping = app.state.stopping.clone();
            stopping.then(cx, |app, cx, ()| {
                app.append_event(ubume_cli::app::Notice::System, "stopped", "the wait ended");
                cx.exit(0);
            });
        });
    });
    assert_eq!(closed(&runner), vec!["sess-old".to_string()]);
    assert_eq!(active_id(&app).as_deref(), Some("chat_a"));
    assert!(
        titles(&app).contains(&"stopped".to_string()),
        "{:?}",
        notices(&app)
    );
    assert!(!titles(&app).iter().any(|title| title.starts_with("error")));
}

#[test]
fn a_session_that_cannot_be_closed_stops_a_relaunch_with_everything_still_held() {
    let (_sandbox, host) = prepared();
    let other = {
        let path = format!(
            "{}/other",
            std::path::Path::new(&host.home).parent().unwrap().display()
        );
        std::fs::create_dir_all(&path).expect("created");
        std::fs::canonicalize(&path)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    let mut app = app(&host, &[]);
    let runner = install(&app, true);
    run_app(&mut app, move |app, cx| {
        open_with_session(app, cx, "sess-1");
        handle_workspace_relaunch(app, cx, &other);
    });
    assert_eq!(closed(&runner), vec!["sess-1".to_string()]);
    assert!(app.handoff.is_none());
    assert!(!app.state.recovery);
    let id = active_id(&app).expect("the chat stays");
    assert!(locked(&host, &id), "the conversation's lock is kept");
    assert_eq!(
        notices(&app),
        vec![(
            "error: Workspace resume failed".to_string(),
            "session/close failed".to_string()
        )]
    );
    let _ = workspace;
}

#[test]
fn a_deferred_session_close_that_fails_skips_the_checkpoint_and_still_ends_the_work() {
    use ubume_cli::app::conversation::use_active_conversation::capture_final;
    use ubume_cli::app::state::app_state::ActiveCheckpoint;
    use ubume_core::workspace::checkpoints::{CheckpointStore, FileCheckpoint};
    use ubume_core::workspace::ownership::acquire_ownership;

    let (_sandbox, host) = prepared();
    std::fs::create_dir_all(workspace(&host)).expect("created");
    let mut app = app(&host, &[]);
    let runner = install(&app, true);
    run_app(&mut app, |app, cx| {
        append_conversation_message(app, cx, user("go"));
        let host = Arc::clone(&app.services.host);
        let root = app.services.workspace_root.clone();
        let id = active_id(app).expect("a chat");
        let store = CheckpointStore::new(&host, &root, &id, None)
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
            run_id: 9,
            checkpoint,
            store: Arc::new(store),
        });
        let lease = acquire_ownership(&host, &root, "execution", &*app.services.clock);
        app.state.workspace_lease = Some(lease.expect("leased"));
        app.state.deferred_route_close = Some("sess-deferred".to_string());
        let stopped = Later::new();
        app.state.process_stopped = stopped.clone();
        capture_final(app, cx, 9);
        stopped.settle(cx, ());
    });
    assert_eq!(closed(&runner), vec!["sess-deferred".to_string()]);
    assert_eq!(app.state.deferred_route_close, None);
    assert_eq!(
        notices(&app),
        vec![(
            "error: Checkpoint unavailable".to_string(),
            "session/close failed".to_string()
        )]
    );
    assert!(
        app.state.checkpoints[0].after.is_none(),
        "the files after the run were never recorded"
    );
    assert!(
        app.state.stopping.value().is_some(),
        "nothing waits forever"
    );
    assert!(!locked(&host, "execution"), "the run's lease is given up");
}
