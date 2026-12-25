//! The question whether files from outside the workspace may be copied in: what confirming
//! copies and which prompt goes on, what cancelling gives back, and files that are gone or
//! cannot be copied.

mod app_overlays;
mod app_support;
mod gaps_run;
#[macro_use]
mod overlays_work;

use std::sync::Arc;

use gaps_run::Scripted;
use overlays_work::world::{World, text, world};
use overlays_work::{Action, act, keys, pace, run_plan, say, screens};
use ubume_cli::app::input::use_workbench_actions::attachments_dir;
use ubume_core::session::types::Screen;

fn run_with(
    world: &World,
    provider: &Arc<Scripted>,
    plan: impl FnOnce() -> Vec<Action>,
) -> (overlays_work::Ran, Vec<String>) {
    let provider: Arc<dyn ubume_core::providers::types::BackendProvider> = provider.clone();
    run_plan(&world.host, 100, 30, Some(provider), |_| plan())
}

/// What the workspace boundary says about the file the prompt names as typed, when the data
/// folder is an allowed writable root.
fn blocked_as_typed(world: &World, project: &str) -> (String, String) {
    (
        "Workspace boundary".to_string(),
        format!(
            "Run blocked: this session can only work inside the locked workspace.\nLocked workspace: {project}\nAllowed writable roots:\n  - {root}/data\nOutside path references:\n  - {root}/home/outside/notes.txt\nUse relative paths inside this workspace, or relaunch the CLI from the folder you want to edit.",
            root = world.root
        ),
    )
}

/// Lets runs name files in the data folder, where the copies go: the workspace boundary
/// would block a prompt that names them otherwise, as it does in the reference.
fn allow_data_folder(world: &World) {
    app_support::write(
        &format!("{}/codex/config.toml", world.root),
        &format!(
            "[sandbox_workspace_write]\nwritable_roots = [\"{}/data\"]\n",
            world.root
        ),
    );
}

const ASKS: &str = "read ../home/outside/notes.txt carefully";

fn asked() -> Vec<Action> {
    plan![pace(70), say(ASKS), pace(300)]
}

#[test]
fn confirming_copies_the_file_and_the_run_gets_the_prompt_with_the_copy() {
    let world = world(&[("home/outside/notes.txt", "outside notes\n")]);
    allow_data_folder(&world);
    let provider = Scripted::answering("done");
    let (ran, pictures) = run_with(&world, &provider, || {
        plan![
            asked(),
            Action::Snap,
            act(|app, _| assert_eq!(*app.state.screen.get(), Screen::ImportConfirmation)),
            keys("\r"),
            pace(500),
        ]
    });
    let shown = screens(&pictures, 100, 30);
    assert!(
        text(&shown[0]).contains("Import once"),
        "{}",
        text(&shown[0])
    );
    let dir = attachments_dir(&ran.app);
    let copy = format!("{dir}/notes.txt");
    assert_eq!(
        std::fs::read_to_string(&copy).expect("copied"),
        "outside notes\n"
    );
    assert_eq!(provider.prompts(), [format!("read {copy} carefully")]);
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
    assert!(ran.app.state.pending_import.get().is_none());
    // The transcript keeps what the person typed.
    assert!(
        format!("{:?}", ran.app.session.latest().static_events).contains(ASKS),
        "the prompt as typed is shown"
    );
}

#[test]
fn the_copy_is_made_but_the_workspace_boundary_blocks_a_prompt_that_names_it() {
    let world = world(&[("home/outside/notes.txt", "outside notes\n")]);
    let provider = Scripted::answering("done");
    let (ran, _) = run_with(&world, &provider, || plan![asked(), keys("\r"), pace(500)]);
    let dir = attachments_dir(&ran.app);
    assert!(std::path::Path::new(&format!("{dir}/notes.txt")).exists());
    assert!(provider.prompts().is_empty(), "the run never started");
    let project = ran.app.services.host.cwd.clone();
    assert_eq!(
        app_overlays::notices(&ran.app),
        [(
            "Workspace boundary".to_string(),
            format!(
                "Run blocked: this session can only work inside the locked workspace.\nLocked workspace: {project}\nOutside path references:\n  - {dir}/notes.txt\nUse relative paths inside this workspace, or relaunch the CLI from the folder you want to edit."
            )
        )]
    );
}

#[test]
fn a_second_file_with_the_same_name_gets_a_numbered_copy() {
    let world = world(&[
        ("home/outside/notes.txt", "one\n"),
        ("home/other/notes.txt", "two\n"),
    ]);
    allow_data_folder(&world);
    let provider = Scripted::answering("done");
    let (ran, _) = run_with(&world, &provider, || {
        plan![
            pace(70),
            say("compare ../home/outside/notes.txt and ../home/other/notes.txt"),
            pace(300),
            keys("\r"),
            pace(500),
        ]
    });
    let dir = attachments_dir(&ran.app);
    assert_eq!(
        std::fs::read_to_string(format!("{dir}/notes.txt")).expect("first"),
        "one\n"
    );
    assert_eq!(
        std::fs::read_to_string(format!("{dir}/notes-1.txt")).expect("second"),
        "two\n"
    );
    assert_eq!(
        provider.prompts(),
        [format!("compare {dir}/notes.txt and {dir}/notes-1.txt")]
    );
}

#[test]
fn cancelling_returns_the_prompt_to_the_composer_and_runs_nothing() {
    for keys_pressed in [vec!["\x1b"], vec!["\x1b[C", "\r"]] {
        let key = format!("{keys_pressed:?}");
        let world = world(&[("home/outside/notes.txt", "outside notes\n")]);
        let provider = Scripted::answering("done");
        let (ran, _) = run_with(&world, &provider, || {
            let mut plan = asked();
            for pressed in &keys_pressed {
                plan.extend(keys(pressed));
            }
            plan.push(pace(300));
            plan
        });
        assert_eq!(*ran.app.state.screen.get(), Screen::Main, "{key:?}");
        assert_eq!(ran.app.session.latest().input_value, ASKS, "{key:?}");
        assert!(provider.prompts().is_empty(), "{key:?}");
        assert!(ran.app.state.pending_import.get().is_none());
        let dir = attachments_dir(&ran.app);
        assert!(
            !std::path::Path::new(&format!("{dir}/notes.txt")).exists(),
            "{key:?}"
        );
    }
}

#[test]
fn a_file_that_vanished_is_left_as_typed_and_nothing_is_reported() {
    let world = world(&[("home/outside/notes.txt", "outside notes\n")]);
    allow_data_folder(&world);
    let provider = Scripted::answering("done");
    let path = format!("{}/home/outside/notes.txt", world.root);
    let (ran, _) = run_with(&world, &provider, || {
        plan![
            asked(),
            act(move |_, _| std::fs::remove_file(&path).expect("remove")),
            keys("\r"),
            pace(500),
        ]
    });
    // Nothing was copied, so the prompt goes on as typed, and as typed it names a file outside
    // the workspace: the boundary stops the run, and no import is reported.
    assert!(provider.prompts().is_empty());
    let project = ran.app.services.host.cwd.clone();
    assert_eq!(
        app_overlays::notices(&ran.app),
        [blocked_as_typed(&world, &project)]
    );
    let dir = attachments_dir(&ran.app);
    assert!(!std::path::Path::new(&format!("{dir}/notes.txt")).exists());
}

#[test]
fn a_file_that_cannot_be_copied_is_reported_and_left_as_typed() {
    let world = world(&[("home/outside/notes.txt", "outside notes\n")]);
    allow_data_folder(&world);
    let provider = Scripted::answering("done");
    let (ran, _) = run_with(&world, &provider, || {
        plan![
            asked(),
            act(|app, _| {
                // A file where the attachments folder should be.
                let dir = attachments_dir(app);
                let parent = std::path::Path::new(&dir).parent().expect("parent");
                std::fs::create_dir_all(parent).expect("parent folder");
                std::fs::write(&dir, "in the way").expect("blocker");
            }),
            keys("\r"),
            pace(500),
        ]
    });
    let dir = attachments_dir(&ran.app);
    assert!(provider.prompts().is_empty());
    let project = ran.app.services.host.cwd.clone();
    assert_eq!(
        app_overlays::notices(&ran.app),
        [
            (
                "Import failed".to_string(),
                format!("Could not import notes.txt: EEXIST: file already exists, mkdir '{dir}'")
            ),
            blocked_as_typed(&world, &project),
        ]
    );
}

#[test]
fn the_keys_move_between_the_two_choices() {
    let world = world(&[("home/outside/notes.txt", "outside notes\n")]);
    let provider = Scripted::answering("done");
    let (_, pictures) = run_with(&world, &provider, || {
        plan![
            asked(),
            Action::Snap,
            keys("\x1b[C"),
            Action::Snap,
            keys("\x1b[D"),
            Action::Snap,
            keys("\t"),
            Action::Snap,
            keys("\x1b"),
        ]
    });
    let shown = screens(&pictures, 100, 30);
    let row = |n: usize| {
        text(&shown[n])
            .lines()
            .find(|line| line.contains("Import once"))
            .unwrap_or_default()
            .to_string()
    };
    assert!(row(0).contains("› Import once"), "{}", row(0));
    assert!(row(1).contains("› Cancel"), "{}", row(1));
    assert!(row(2).contains("› Import once"), "{}", row(2));
    assert!(row(3).contains("› Cancel"), "{}", row(3));
}

#[test]
fn confirming_an_import_in_plan_mode_goes_to_read_only_plan_generation() {
    let world = world(&[("home/outside/notes.txt", "outside notes\n")]);
    allow_data_folder(&world);
    let provider = Scripted::answering("1. Read the notes");
    let (ran, _) = run_with(&world, &provider, || {
        plan![
            act(
                |app, _| ubume_cli::app::settings::use_runtime_settings::update_runtime_config(
                    app,
                    |runtime| runtime.plan_mode = true
                )
            ),
            pace(100),
            asked(),
            act(|app, _| assert_eq!(*app.state.screen.get(), Screen::ImportConfirmation)),
            keys("\r"),
            pace(500),
        ]
    });
    let dir = attachments_dir(&ran.app);
    let copy = format!("{dir}/notes.txt");
    let calls = provider.calls.lock().expect("calls").clone();
    assert_eq!(calls.len(), 1, "{:?}", provider.prompts());
    // A planning prompt carries the rewritten task; it is not the task sent as a normal run.
    assert_ne!(calls[0].prompt, format!("read {copy} carefully"));
    assert!(
        calls[0].prompt.contains(&format!("read {copy} carefully")),
        "{}",
        calls[0].prompt
    );
    let policy = &calls[0].options.runtime.policy;
    assert_eq!(
        policy.sandbox_mode,
        ubume_core::config::runtime_types::ResolvedSandboxMode::ReadOnly
    );
    assert_eq!(
        policy.approval_policy,
        ubume_core::config::runtime_types::ResolvedApprovalPolicy::Untrusted
    );
    assert!(matches!(
        ran.app.state.plan_flow.get(),
        ubume_core::session::plan_flow::PlanFlowState::AwaitingAction { .. }
    ));
}
