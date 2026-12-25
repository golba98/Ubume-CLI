//! Rewinding to a checkpoint in all three modes, from two real runs that change files to the
//! restored files, the branched conversation and the reset scratch state, and the refusals and
//! failures after which nothing may be half done.

mod app_conversation;
mod app_support;
mod gaps_run;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use app_support::{app_with_provider, run_app};
use gaps_run::{Scripted, after, lease_on_disk, notices, prepared_openai, submit, until};
use ubume_cli::app::App;
use ubume_cli::app::input::use_workbench_actions::rewind;
use ubume_cli::runtime::event_loop::Cx;
use ubume_core::providers::types::ProviderEvent;
use ubume_core::session::types::TimelineEvent;
use ubume_core::workspace::checkpoints::{CheckpointStore, FileCheckpoint, RestoreOperation};
use ubume_core::workspace::ownership::{OwnershipLease, acquire_ownership};
use ubume_ui::panels::workbench_panel::RecoveryMode;

/// A provider that edits files for each prompt: "first" creates one.txt and changes keep.txt,
/// "second" creates two.txt.
fn editing(project: String) -> Arc<Scripted> {
    Scripted::new(move |prompt, _, handlers, _| {
        let write = |name: &str, text: &str| {
            std::fs::write(format!("{project}/{name}"), text).expect("written");
        };
        if prompt == "first" {
            write("one.txt", "one\n");
            write("keep.txt", "changed by the first run\n");
        } else {
            write("two.txt", "two\n");
        }
        handlers.event(ProviderEvent::Response(
            "I made the changes you asked for and checked each of the files.".to_string(),
        ));
    })
}

fn finished(app: &App, runs: usize) -> bool {
    app.state.active_run_id.is_none()
        && app.state.checkpoints.len() == runs
        && app
            .state
            .checkpoints
            .last()
            .is_some_and(|checkpoint| checkpoint.after.is_some())
        && app.state.workspace_lease.is_none()
}

/// Runs "first" and "second" to the end, then `then`.
fn after_two_runs(cx: &mut Cx<App>, then: impl FnOnce(&mut App, &mut Cx<App>) + 'static) {
    after(100, cx, |app, cx| {
        submit(app, cx, "first");
        until(
            cx,
            |app| finished(app, 1),
            |app, cx| {
                submit(app, cx, "second");
                until(cx, |app| finished(app, 2), then);
            },
        );
    });
}

/// What a test checks once the rewind is over.
struct Outcome {
    result: Result<(), String>,
}

fn operations_for(app: &App, checkpoint: &FileCheckpoint) -> Vec<RestoreOperation> {
    let id = app
        .state
        .active_conversation
        .as_ref()
        .expect("a conversation")
        .metadata
        .id
        .clone();
    let store = CheckpointStore::new(&app.services.host, &app.services.workspace_root, &id, None)
        .expect("a store");
    // The panel previews every checkpoint from the chosen one on.
    let from = app
        .state
        .checkpoints
        .iter()
        .position(|point| point.id == checkpoint.id)
        .expect("a checkpoint");
    store
        .preview(&app.state.checkpoints[from..])
        .expect("a preview")
}

/// Runs two runs, rewinds to the first checkpoint in `mode`, and returns the application.
fn rewound(
    mode: RecoveryMode,
    setup: impl FnOnce(&App) -> Option<OwnershipLease> + 'static,
) -> (App, Outcome, String) {
    let (sandbox, host) = prepared_openai();
    std::fs::write(format!("{}/keep.txt", host.cwd), "keep\n").expect("keep");
    let provider = editing(host.cwd.clone());
    let mut app = app_with_provider(&host, Some(provider));
    let result: Arc<Mutex<Option<Result<(), String>>>> = Arc::default();
    let sink = Arc::clone(&result);
    let held: Rc<RefCell<Option<OwnershipLease>>> = Rc::default();
    let hold = Rc::clone(&held);
    let original: Arc<Mutex<String>> = Arc::default();
    let original_sink = Arc::clone(&original);
    run_app(&mut app, move |_, cx| {
        after_two_runs(cx, move |app, cx| {
            *original_sink.lock().expect("id") = app
                .state
                .active_conversation
                .as_ref()
                .expect("a conversation")
                .metadata
                .id
                .clone();
            let checkpoint = app.state.checkpoints[0].clone();
            let operations = operations_for(app, &checkpoint);
            // Whatever changes after the panel previewed the restore.
            *hold.borrow_mut() = setup(app);
            rewind(app, cx, checkpoint, mode, operations).then(cx, move |_, _, outcome| {
                *sink.lock().expect("sink") = Some(outcome);
            });
        });
    });
    let outcome = Outcome {
        result: result
            .lock()
            .expect("result")
            .clone()
            .expect("the rewind ended"),
    };
    let id = original.lock().expect("id").clone();
    drop(held);
    std::mem::forget(sandbox);
    (app, outcome, id)
}

fn file(app: &App, name: &str) -> Option<String> {
    std::fs::read_to_string(format!("{}/{name}", app.services.workspace_root)).ok()
}

fn user_prompts(app: &App) -> Vec<String> {
    let session = app.session.latest();
    session
        .static_events
        .iter()
        .chain(&session.active_events)
        .filter_map(|event| match event {
            TimelineEvent::User(user) => Some(user.prompt.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn rewinding_files_restores_them_and_leaves_the_conversation_alone() {
    let (app, outcome, id) = rewound(RecoveryMode::Files, |_| None);
    assert_eq!(outcome.result, Ok(()));
    assert_eq!(file(&app, "keep.txt").as_deref(), Some("keep\n"));
    assert_eq!(file(&app, "one.txt"), None);
    assert_eq!(file(&app, "two.txt"), None);
    // The conversation is the same one, with both turns.
    assert_eq!(
        app.state
            .active_conversation
            .as_ref()
            .expect("kept")
            .metadata
            .id,
        id
    );
    assert_eq!(user_prompts(&app), ["first", "second"]);
    // Old file chains describe a workspace that is gone.
    assert_eq!(app.state.checkpoints.len(), 2);
    assert!(
        app.state
            .checkpoints
            .iter()
            .all(|point| point.recovery_invalidated == Some(true))
    );
    assert!(app.state.restored_file_boundary.is_some());
    assert_eq!(
        notices(&app),
        [(
            "File recovery".to_string(),
            "Restored supported file edits. Earlier checkpoints remain available for conversation rewind."
                .to_string()
        )]
    );
    assert!(!app.state.recovery);
    assert!(!lease_on_disk(&app));
    assert_eq!(app.session.latest().input_value, "");
}

#[test]
fn rewinding_the_conversation_branches_it_and_returns_the_prompt_to_the_composer() {
    let (app, outcome, id) = rewound(RecoveryMode::Conversation, |_| None);
    assert_eq!(outcome.result, Ok(()));
    // The files are untouched.
    assert_eq!(file(&app, "one.txt").as_deref(), Some("one\n"));
    assert_eq!(file(&app, "two.txt").as_deref(), Some("two\n"));
    let branch = app.state.active_conversation.as_ref().expect("a branch");
    assert_ne!(branch.metadata.id, id);
    assert_eq!(
        branch.metadata.parent_conversation_id.as_deref(),
        Some(id.as_str())
    );
    assert_eq!(
        branch.metadata.parent_checkpoint_id,
        Some(app_checkpoint_id(&app, &id))
    );
    // The branch keeps the messages before the chosen turn: none, for the first.
    assert!(branch.messages.is_empty());
    // The rewound prompt is back in the composer, with the cursor at its end.
    assert_eq!(app.session.latest().input_value, "first");
    assert_eq!(app.session.latest().cursor, 5);
    // The scratch state is reset.
    assert!(app.state.checkpoints.is_empty());
    assert!(app.state.restored_file_boundary.is_none());
    assert!(app.state.prompt_queue.items.is_empty());
    assert_eq!(
        *app.state.plan_flow.latest(),
        ubume_core::session::plan_flow::PlanFlowState::Idle
    );
    assert!(
        user_prompts(&app).is_empty(),
        "the transcript is what it was before the turn"
    );
    assert!(notices(&app).is_empty(), "{:?}", notices(&app));
    assert!(!app.state.recovery);
    assert!(!lease_on_disk(&app));
    // The original conversation is still saved, with both turns.
    let original = app_conversation::load(&app.services.host, &id).expect("the original");
    assert_eq!(original.messages.len(), 4);
}

/// The id of the first checkpoint of the original conversation: the id of its first run.
fn app_checkpoint_id(app: &App, id: &str) -> String {
    let original = app_conversation::load(&app.services.host, id).expect("the original");
    original.session.expect("a snapshot").checkpoints[0]
        .id
        .clone()
}

#[test]
fn rewinding_both_restores_the_files_and_branches() {
    let (app, outcome, id) = rewound(RecoveryMode::Both, |_| None);
    assert_eq!(outcome.result, Ok(()));
    assert_eq!(file(&app, "keep.txt").as_deref(), Some("keep\n"));
    assert_eq!(file(&app, "one.txt"), None);
    let branch = app.state.active_conversation.as_ref().expect("a branch");
    assert_ne!(branch.metadata.id, id);
    assert_eq!(app.session.latest().input_value, "first");
    // The notice of the restore is in the transcript that was replaced... as a notice of the
    // new one, since the restore came first.
    assert!(!app.state.recovery);
    assert!(
        app.state.checkpoints.is_empty(),
        "the scratch state was reset by the branch"
    );
    assert!(app.state.restored_file_boundary.is_none());
    assert!(!lease_on_disk(&app));
}

/// What a failed rewind leaves: nothing changed, nothing held, the recovery over.
fn assert_untouched(app: &App, id: &str, held_elsewhere: bool) {
    assert!(!app.state.recovery, "the recovery never ended");
    assert_eq!(
        lease_on_disk(app),
        held_elsewhere,
        "the workspace is not as it was found"
    );
    assert!(app.state.workspace_lease.is_none());
    assert_eq!(
        app.state
            .active_conversation
            .as_ref()
            .expect("kept")
            .metadata
            .id,
        id
    );
    assert_eq!(user_prompts(app), ["first", "second"]);
    assert_eq!(app.state.checkpoints.len(), 2);
    assert!(
        app.state
            .checkpoints
            .iter()
            .all(|point| point.recovery_invalidated.is_none())
    );
    assert!(app.state.restored_file_boundary.is_none());
    assert!(notices(app).is_empty(), "{:?}", notices(app));
    assert_eq!(app.session.latest().input_value, "");
}

#[test]
fn a_workspace_another_process_holds_refuses_the_rewind_untouched() {
    let (app, outcome, id) = rewound(RecoveryMode::Both, |app| {
        Some(
            acquire_ownership(
                &app.services.host,
                &app.services.workspace_root,
                "execution",
                &*app.services.clock,
            )
            .expect("held"),
        )
    });
    let message = outcome.result.expect_err("refused");
    assert!(
        message.starts_with("Another Ubume instance (process "),
        "{message}"
    );
    assert_untouched(&app, &id, true);
    assert_eq!(file(&app, "one.txt").as_deref(), Some("one\n"));
}

#[test]
fn a_restore_that_cannot_be_done_leaves_no_branch_and_no_invalidated_checkpoints() {
    for mode in [RecoveryMode::Files, RecoveryMode::Both] {
        let (app, outcome, id) = rewound(mode, |app| {
            // A file the run made was edited since: the restore does not know what it would
            // be overwriting.
            std::fs::write(
                format!("{}/one.txt", app.services.workspace_root),
                "edited by the user\n",
            )
            .expect("edited");
            None
        });
        println!("{mode:?}: {:?}", outcome.result);
        assert!(outcome.result.is_err(), "{mode:?} was not refused");
        assert_untouched(&app, &id, false);
        assert_eq!(
            file(&app, "one.txt").as_deref(),
            Some("edited by the user\n")
        );
        assert_eq!(
            file(&app, "keep.txt").as_deref(),
            Some("changed by the first run\n")
        );
    }
}

fn plain_app() -> (App, ubume_testkit::IsolatedEnv) {
    let (sandbox, host) = app_support::prepared();
    gaps_run::project(&host);
    (
        app_with_provider(&host, Some(Scripted::answering("x"))),
        sandbox,
    )
}

#[test]
fn a_rewind_with_a_run_active_or_a_submission_or_no_conversation_is_refused() {
    let (mut app, _sandbox) = plain_app();
    let results: Arc<Mutex<Vec<Result<(), String>>>> = Arc::default();
    let sink = Arc::clone(&results);
    run_app(&mut app, move |app, cx| {
        let point = FileCheckpoint {
            id: "1".to_string(),
            turn_id: 0,
            message_count: 0,
            prompt: "p".to_string(),
            before: ubume_core::workspace::checkpoints::FileBoundary {
                files: Default::default(),
                complete: true,
                skipped: Vec::new(),
            },
            after: None,
            recovery_invalidated: None,
        };
        for number in 0..3 {
            match number {
                0 => {
                    app.state.active_run_id = Some(5);
                }
                1 => {
                    app.state.active_run_id = None;
                    app.state.submission = true;
                }
                _ => app.state.submission = false,
            }
            let sink = Arc::clone(&sink);
            rewind(app, cx, point.clone(), RecoveryMode::Both, Vec::new())
                .then(cx, move |_, _, outcome| {
                    sink.lock().expect("sink").push(outcome)
                });
        }
    });
    assert_eq!(
        *results.lock().expect("results"),
        [
            Err("Stop the current operation before rewinding.".to_string()),
            Err("Stop the current operation before rewinding.".to_string()),
            Err("No conversation to rewind.".to_string()),
        ]
    );
    assert!(!app.state.recovery);
}
