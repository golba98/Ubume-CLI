//! The workbench's keys and what they reach: the queue actions, the previews of a rewind, the
//! rewind itself, and the answers that arrive late.

mod app_overlays;
mod app_support;
mod gaps_run;
#[macro_use]
mod overlays_work;

use overlays_work::world::World;
use overlays_work::world::{run, text, world};
use overlays_work::{Action, act, keys, pace, say, screens, see, until};
use ubume_cli::app::App;
use ubume_cli::app::input::use_workbench_actions::open_workbench;
use ubume_core::session::types::Screen;
use ubume_ui::panels::workbench_panel::WorkbenchView;

fn queued(app: &App) -> Vec<String> {
    app.state
        .prompt_queue
        .items
        .iter()
        .map(|item| item.submitted.clone())
        .collect()
}

/// A run held at its gate with three prompts behind it, and the queue open.
fn queue_open(gate: &str) -> Vec<Action> {
    let gate = gate.to_string();
    let _ = gate;
    plan![
        pace(70),
        say("first prompt"),
        pace(300),
        say("second prompt"),
        pace(100),
        say("third prompt"),
        pace(100),
        say("/queue"),
    ]
}

fn release(gate: &str) -> Vec<Action> {
    let gate = gate.to_string();
    vec![
        act(move |_, _| std::fs::write(&gate, "").expect("the gate")),
        pace(400),
    ]
}

#[test]
fn the_queue_keys_move_pause_remove_and_edit_prompts() {
    let world = world(&[]);
    let (ran, pictures) = run(&world, "gated", || {
        plan![
            queue_open(&world.gate),
            Action::Snap,
            keys("]"),
            act(|app, _| {
                assert_eq!(queued(app), ["third prompt", "second prompt"], "moved down");
            }),
            // The selection stays at the top, so moving that prompt up changes nothing.
            keys("["),
            act(|app, _| {
                assert_eq!(queued(app), ["third prompt", "second prompt"], "at the top");
            }),
            keys("\x1b[B"),
            keys("["),
            act(|app, _| {
                assert_eq!(queued(app), ["second prompt", "third prompt"], "moved up");
            }),
            keys(" "),
            act(|app, _| assert!(app.state.prompt_queue.paused, "paused")),
            keys(" "),
            act(|app, _| assert!(!app.state.prompt_queue.paused, "resumed")),
            keys("d"),
            act(|app, _| assert_eq!(queued(app), ["second prompt"], "removed")),
            keys("e"),
            act(|app, _| {
                assert!(queued(app).is_empty(), "taken out to be edited");
                assert_eq!(app.session.latest().input_value, "second prompt");
                assert_eq!(*app.state.screen.get(), Screen::Main);
            }),
            release(&world.gate),
        ]
    });
    let shown = screens(&pictures, 100, 30);
    assert!(text(&shown[0]).contains("QUEUE"), "{}", text(&shown[0]));
    assert!(
        text(&shown[0]).contains("third prompt"),
        "{}",
        text(&shown[0])
    );
    assert!(queued(&ran.app).is_empty());
}

#[test]
fn editing_a_queued_prompt_is_refused_while_the_composer_holds_a_draft() {
    let world = world(&[]);
    let (ran, _) = run(&world, "gated", || {
        plan![
            queue_open(&world.gate),
            act(|app, _| {
                app.dispatch(ubume_core::session::app_session::SessionAction::SetInput {
                    value: "my own draft".to_string(),
                    cursor: None,
                })
            }),
            keys("e"),
            act(|app, _| {
                assert_eq!(app.session.latest().input_value, "my own draft");
                assert_eq!(queued(app).len(), 2, "nothing was taken out");
                assert_eq!(*app.state.screen.get(), Screen::WorkbenchPanel);
            }),
            release(&world.gate),
        ]
    });
    let said = app_overlays::notices(&ran.app);
    assert!(
        said.iter().any(|(title, body)| title == "Draft retained"
            && body == "Clear or submit the current draft before editing a queued instruction."),
        "{said:?}"
    );
}

#[test]
fn escape_closes_the_workbench() {
    let world = world(&[]);
    let (ran, _) = run(&world, "none", || {
        plan![
            pace(70),
            act(|app, cx| open_workbench(app, cx, WorkbenchView::Transcript)),
            pace(60),
            keys("\x1b"),
            pace(60),
        ]
    });
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
}

/// Waits until the run has ended and the files as it left them are on record. A panel opened
/// before that shows no checkpoint until something else redraws it, as in the reference.
fn recorded() -> Vec<Action> {
    until("the run's checkpoint is complete", |app| {
        app.state
            .checkpoints
            .last()
            .is_some_and(|checkpoint| checkpoint.after.is_some())
    })
}

/// Waits until a rewind has closed the workbench.
fn closed() -> Vec<Action> {
    until("the workbench is closed", |app| {
        *app.state.screen.get() == Screen::Main
    })
}

/// A finished run that wrote `notes.txt`, with the rewind list open.
fn after_run() -> Vec<Action> {
    plan![
        pace(70),
        say("add the notes file"),
        recorded(),
        say("/rewind"),
        see("Before: add the notes file"),
    ]
}

fn notes(world: &World) -> Option<String> {
    std::fs::read_to_string(format!("{}/project/notes.txt", world.root)).ok()
}

#[test]
fn a_conversation_preview_needs_no_answer_and_a_files_preview_lists_the_restore() {
    let world = world(&[("project/keep.txt", "keep\n")]);
    let (_, pictures) = run(&world, "writer", || {
        plan![
            after_run(),
            Action::Snap,
            keys("c"),
            Action::Snap,
            keys("\x1b"),
            Action::Snap,
            keys("f"),
            see("DELETE notes.txt"),
            Action::Snap,
            pace(2000),
            Action::Snap,
        ]
    });
    let shown = screens(&pictures, 100, 30);
    let row = |n: usize| {
        text(&shown[n])
            .lines()
            .nth(8)
            .unwrap_or_default()
            .to_string()
    };
    assert!(
        row(0).contains("Before: add the notes file"),
        "{}",
        text(&shown[0])
    );
    assert!(
        row(1).contains("Restore conversation before: add the notes file"),
        "{}",
        text(&shown[1])
    );
    assert!(
        row(2).contains("Before: add the notes file"),
        "{}",
        text(&shown[2])
    );
    assert!(
        text(&shown[3]).contains("DELETE notes.txt"),
        "{}",
        text(&shown[3])
    );
}

#[test]
fn a_preview_answer_that_arrives_after_the_panel_closed_shows_nowhere() {
    let world = world(&[("project/keep.txt", "keep\n")]);
    let (ran, pictures) = run(&world, "writer", || {
        plan![
            after_run(),
            // The key and the close are one turn: the answer finds no panel.
            act(|app, cx| {
                overlays_work::press_text(app, cx, "f");
                app.state.screen.set(Screen::Main);
            }),
            pace(600),
            Action::Snap,
        ]
    });
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
    let shown = screens(&pictures, 100, 30);
    assert!(!text(&shown[0]).contains("restore"), "{}", text(&shown[0]));
    assert!(app_overlays::notices(&ran.app).is_empty());
}

#[test]
fn a_preview_answer_for_an_earlier_panel_is_not_shown_in_a_newer_one() {
    let world = world(&[("project/keep.txt", "keep\n")]);
    let (ran, pictures) = run(&world, "writer", || {
        plan![
            after_run(),
            act(|app, cx| {
                overlays_work::press_text(app, cx, "f");
                // Closed and another view opened before the answer: a new panel.
                app.state.screen.set(Screen::Main);
                open_workbench(app, cx, WorkbenchView::Queue);
            }),
            pace(600),
            Action::Snap,
        ]
    });
    assert_eq!(*ran.app.state.screen.get(), Screen::WorkbenchPanel);
    let shown = screens(&pictures, 100, 30);
    let screen = text(&shown[0]);
    assert!(screen.contains("QUEUE"), "{screen}");
    assert!(!screen.contains("working…"), "{screen}");
    assert!(!screen.contains("Restore"), "{screen}");
}

#[test]
fn rewinding_to_a_checkpoint_restores_the_files_and_closes() {
    let world = world(&[("project/keep.txt", "keep\n")]);
    let (ran, _) = run(&world, "writer", || {
        plan![
            after_run(),
            keys("b"),
            see("DELETE notes.txt"),
            keys("\r"),
            closed(),
        ]
    });
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
    assert_eq!(notes(&world), None, "the file the run wrote is gone again");
    assert_eq!(
        std::fs::read_to_string(format!("{}/project/keep.txt", world.root)).expect("kept"),
        "keep\n"
    );
}

/// A finished run that wrote `notes.txt`, with the file list of the diff open.
fn after_run_diff() -> Vec<Action> {
    plan![
        pace(70),
        say("add the notes file"),
        recorded(),
        say("/diff"),
        see("› notes.txt"),
    ]
}

#[test]
fn a_files_patch_is_shown_when_it_arrives() {
    let world = world(&[("project/keep.txt", "keep\n")]);
    let (_, pictures) = run(&world, "writer", || {
        plan![
            after_run_diff(),
            Action::Snap,
            keys("\r"),
            see("+line three"),
            Action::Snap,
        ]
    });
    let shown = screens(&pictures, 100, 30);
    assert!(
        text(&shown[0]).contains("› notes.txt"),
        "{}",
        text(&shown[0])
    );
    let patch = text(&shown[1]);
    assert!(patch.contains("@@ -0,0 +1,3 @@"), "{patch}");
    assert!(patch.contains("+line three"), "{patch}");
    assert!(!patch.contains("working…"), "{patch}");
}

#[test]
fn a_patch_that_arrives_after_the_panel_closed_shows_nowhere() {
    let world = world(&[("project/keep.txt", "keep\n")]);
    let (ran, pictures) = run(&world, "writer", || {
        plan![
            after_run_diff(),
            act(|app, cx| {
                overlays_work::press_text(app, cx, "\r");
                app.state.screen.set(Screen::Main);
            }),
            pace(600),
            Action::Snap,
        ]
    });
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
    let shown = screens(&pictures, 100, 30);
    assert!(!text(&shown[0]).contains("@@ -0,0"), "{}", text(&shown[0]));
    assert!(app_overlays::notices(&ran.app).is_empty());
}

#[test]
fn a_patch_for_an_earlier_panel_is_not_shown_in_a_newer_one() {
    let world = world(&[("project/keep.txt", "keep\n")]);
    let (ran, pictures) = run(&world, "writer", || {
        plan![
            after_run_diff(),
            act(|app, cx| {
                overlays_work::press_text(app, cx, "\r");
                app.state.screen.set(Screen::Main);
                // Another view is another panel: its own state and its own questions.
                open_workbench(app, cx, WorkbenchView::Queue);
            }),
            pace(600),
            Action::Snap,
        ]
    });
    assert_eq!(*ran.app.state.screen.get(), Screen::WorkbenchPanel);
    let screen = text(&screens(&pictures, 100, 30)[0]);
    assert!(screen.contains("QUEUE"), "{screen}");
    assert!(!screen.contains("@@ -0,0"), "{screen}");
    assert!(!screen.contains("working…"), "{screen}");
}

#[test]
fn a_rewind_that_finishes_after_the_panel_closed_still_restores_and_leaves_the_screen_closed() {
    let world = world(&[("project/keep.txt", "keep\n")]);
    let written = format!("{}/project/notes.txt", world.root);
    let (ran, _) = run(&world, "writer", || {
        plan![
            after_run(),
            keys("b"),
            see("DELETE notes.txt"),
            act(|app, cx| {
                overlays_work::press_text(app, cx, "\r");
                app.state.screen.set(Screen::Main);
            }),
            until("the file is gone", move |_| {
                !std::path::Path::new(&written).exists()
            }),
            pace(300),
        ]
    });
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
    assert_eq!(notes(&world), None, "the file the run wrote is gone again");
}

#[test]
fn a_finished_rewind_closes_whatever_screen_is_open_then() {
    let world = world(&[("project/keep.txt", "keep\n")]);
    let (ran, _) = run(&world, "writer", || {
        plan![
            after_run(),
            keys("b"),
            see("DELETE notes.txt"),
            act(|app, cx| {
                overlays_work::press_text(app, cx, "\r");
                // Another panel has taken the place of the one that asked.
                app.state.screen.set(Screen::Main);
                open_workbench(app, cx, WorkbenchView::Queue);
            }),
            closed(),
        ]
    });
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
    assert_eq!(notes(&world), None);
}
