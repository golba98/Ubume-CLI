//! The composer inside the application: keys typed into it, what it asks the application to
//! do, and what the input hooks do in answer. Tests that would reach a part of the
//! application that is not written yet are ignored with the name of the package they wait for.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

mod app_support;

use std::sync::Arc;
use std::time::Duration;

use app_support::{app, prepared, run_app, run_app_shown, write};
use ubume_cli::app::App;
use ubume_cli::app::input::use_composer_editing::{ClipboardBridge, handle_paste_image};
use ubume_cli::app::input::use_workbench_actions::{
    change_queue, handle_external_editor, handle_import_cancel, handle_queue_action,
};
use ubume_cli::app::screen;
use ubume_cli::app::state::app_state::PendingImport;
use ubume_cli::runtime::event_loop::Cx;
use ubume_cli::runtime::input::Delivery;
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::prompt_queue::queued_prompt;
use ubume_core::session::types::Screen;
use ubume_term::input::parse_input;
use ubume_ui::chrome::composer::composer_model::InterruptHint;
use ubume_ui::panels::workbench_panel::QueueAction;

/// Presses the keys of `text` as one read of the terminal.
fn press(app: &mut App, cx: &mut Cx<App>, text: &str) {
    let batch = vec![
        Delivery::Chunk(text.to_string()),
        Delivery::Input {
            text: text.to_string(),
            key: parse_input(text),
        },
    ];
    screen::input(app, cx, batch);
}

fn after(ms: u64, cx: &mut Cx<App>, task: impl FnOnce(&mut App, &mut Cx<App>) + 'static) {
    cx.set_timeout(Duration::from_millis(ms), task);
}

fn draft(app: &App) -> String {
    app.session.latest().input_value.clone()
}

#[test]
fn typed_text_becomes_the_draft_and_shows_in_the_composer() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let (_, grid) = run_app_shown(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            for letter in ["h", "e", "l", "l", "o"] {
                press(app, cx, letter);
            }
        });
    });
    assert_eq!(draft(&app), "hello");
    assert!(
        grid.text().iter().any(|row| row.contains("❯ hello")),
        "{:#?}",
        grid.text()
    );
}

#[test]
fn ctrl_c_on_an_empty_composer_asks_for_confirmation_and_forgets_after_two_seconds() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| press(app, cx, "\x03"));
        after(1_000, cx, |app, _| {
            assert_eq!(
                *app.state.interrupt_hint.get(),
                Some(InterruptHint::ConfirmExit)
            );
        });
        after(2_500, cx, |app, _| {
            assert_eq!(*app.state.interrupt_hint.get(), None);
        });
    });
    assert_eq!(*app.state.interrupt_hint.get(), None);
}

#[test]
fn ctrl_c_with_a_draft_clears_it_before_it_asks_to_exit() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            app.dispatch(SessionAction::SetInput {
                value: "half a thought".to_string(),
                cursor: None,
            });
            press(app, cx, "\x03");
        });
    });
    assert_eq!(draft(&app), "");
    assert_eq!(*app.state.interrupt_hint.get(), None);
}

fn png() -> Vec<u8> {
    let mut data = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    data.extend_from_slice(b"not really an image");
    data
}

#[test]
fn a_pasted_image_becomes_a_chip_at_the_cursor_and_is_kept_for_the_prompt() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let bridge: ClipboardBridge = Arc::new(|_, _| Ok(png()));
    app.screen.composer.clipboard_bridge = Some(bridge);
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            app.dispatch(SessionAction::SetInput {
                value: "look at".to_string(),
                cursor: None,
            });
            handle_paste_image(app, cx, false);
        });
    });
    let value = draft(&app);
    assert!(value.starts_with("look at [Image: "), "{value:?}");
    assert_eq!(app.state.image_attachments.len(), 1);
    let (token, attachment) = app.state.image_attachments.iter().next().expect("one");
    assert!(value.ends_with(token.as_str()));
    assert!(std::path::Path::new(&attachment.path).exists());
    assert_eq!(attachment.bytes as usize, png().len());
}

#[test]
fn a_clipboard_without_an_image_is_reported_in_the_transcript() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let bridge: ClipboardBridge = Arc::new(|_, _| Err("nothing here".to_string()));
    app.screen.composer.clipboard_bridge = Some(bridge);
    let (_, grid) = run_app_shown(&mut app, |app, cx| handle_paste_image(app, cx, true));
    assert!(app.state.image_attachments.is_empty());
    assert!(
        grid.text()
            .iter()
            .any(|row| row.contains("Clipboard image unavailable")),
        "{:#?}",
        grid.text()
    );
}

#[test]
fn editing_a_queued_prompt_keeps_a_draft_and_says_so() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, _| {
        // An idle application would start the prompt.
        app.state.prompt_queue.paused = true;
        let item = queued_prompt("later", "later", &[], &*app.services.clock);
        app.state.prompt_queue.push(item.clone());
        app.dispatch(SessionAction::SetInput {
            value: "a draft".to_string(),
            cursor: None,
        });
        change_queue(app, QueueAction::Edit, Some(&item.id));
    });
    assert_eq!(draft(&app), "a draft");
    assert_eq!(app.state.prompt_queue.items.len(), 1);
}

#[test]
fn editing_a_queued_prompt_puts_it_in_an_empty_composer_and_closes_the_panel() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, _| {
        let item = queued_prompt("later", "later", &[], &*app.services.clock);
        app.state.prompt_queue.push(item.clone());
        app.state.screen.set(Screen::WorkbenchPanel);
        change_queue(app, QueueAction::Edit, Some(&item.id));
    });
    assert!(draft(&app).starts_with("later"));
    assert!(app.state.prompt_queue.items.is_empty());
    assert_eq!(*app.state.screen.get(), Screen::Main);
}

#[test]
fn the_queue_pauses_continues_and_reorders() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, _| {
        let first = queued_prompt("one", "one", &[], &*app.services.clock);
        let second = queued_prompt("two", "two", &[], &*app.services.clock);
        app.state.prompt_queue.push(first.clone());
        app.state.prompt_queue.push(second.clone());
        change_queue(app, QueueAction::Down, Some(&first.id));
        change_queue(app, QueueAction::Pause, None);
    });
    let order: Vec<&str> = app
        .state
        .prompt_queue
        .items
        .iter()
        .map(|item| item.display.as_str())
        .collect();
    assert_eq!(order, ["two", "one"]);
    assert!(app.state.prompt_queue.paused);
    run_app(&mut app, |app, _| {
        change_queue(app, QueueAction::Continue, None);
        let id = app.state.prompt_queue.items[0].id.clone();
        change_queue(app, QueueAction::Remove, Some(&id));
    });
    assert!(!app.state.prompt_queue.paused);
    assert_eq!(app.state.prompt_queue.items.len(), 1);
}

#[test]
fn cancelling_an_import_returns_the_prompt_to_the_composer_with_the_cursor_at_its_end() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        app.state.pending_import.set(Some(PendingImport {
            prompt: "read /outside/日本 😀".to_string(),
            provider_prompt: "read /outside/日本 😀".to_string(),
            files: Vec::new(),
            attachments_dir: String::new(),
        }));
        app.state.screen.set(Screen::ImportConfirmation);
        after(100, cx, handle_import_cancel);
    });
    assert_eq!(draft(&app), "read /outside/日本 😀");
    assert_eq!(
        app.session.latest().cursor,
        "read /outside/日本 😀".encode_utf16().count()
    );
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert!(app.state.pending_import.get().is_none());
}

#[cfg(unix)]
#[test]
fn the_external_editor_gets_the_draft_and_its_result_replaces_it() {
    let (sandbox, mut host) = prepared();
    let editor = sandbox.root().join("fake-editor.sh");
    write(
        &editor.display().to_string(),
        "#!/bin/sh\nIFS= read -r line < \"$1\"\nprintf 'edited: %s' \"$line\" > \"$1\"\n",
    );
    ubume_testkit::make_executable(&editor);
    host.env.set("VISUAL", &editor.display().to_string());
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        app.dispatch(SessionAction::SetInput {
            value: "draft".to_string(),
            cursor: None,
        });
        handle_external_editor(app, cx);
    });
    assert_eq!(draft(&app), "edited: draft");
    assert!(!app.state.submission);
}

#[test]
fn an_editor_that_is_not_set_up_is_reported_and_the_submission_guard_released() {
    let (_sandbox, mut host) = prepared();
    host.env.remove("VISUAL");
    host.env.remove("EDITOR");
    let mut app = app(&host, &[]);
    let (_, grid) = run_app_shown(&mut app, handle_external_editor);
    assert!(!app.state.submission);
    assert!(
        grid.text()
            .iter()
            .any(|row| row.contains("External editor")),
        "{:#?}",
        grid.text()
    );
}

#[test]
fn a_queue_action_saves_the_workbench_and_tells_it_so() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        handle_queue_action(app, cx, QueueAction::Pause, None);
    });
    assert!(app.state.prompt_queue.paused);
    assert_eq!(*app.state.workbench_version.get(), 1);
}

// ─── The plan's own prompts in the composer slot ─────────────────────────────────────────

fn plan_state(feedback: bool) -> ubume_core::session::plan_flow::PlanFlowState {
    use ubume_core::config::settings::Mode;
    use ubume_core::session::plan_flow::{PlanFeedbackMode, PlanFlowState};
    if feedback {
        PlanFlowState::CollectingFeedback {
            original_prompt: "do it".to_string(),
            execution_mode: Mode::Suggest,
            constraints: Vec::new(),
            plan_file_path: None,
            current_plan: "1. step".to_string(),
            mode: PlanFeedbackMode::Revise,
        }
    } else {
        PlanFlowState::AwaitingAction {
            original_prompt: "do it".to_string(),
            execution_mode: Mode::Suggest,
            constraints: Vec::new(),
            plan_file_path: None,
            current_plan: "1. step".to_string(),
        }
    }
}

#[test]
fn a_plan_awaiting_review_replaces_the_composer_with_its_choices() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let (_, grid) = run_app_shown(&mut app, |app, _| {
        app.state.plan_flow.set(plan_state(false));
    });
    let text = grid.text().join("\n");
    assert!(!text.contains("Ask Ubume"), "{text}");
    assert!(text.contains("Implement"), "{text}");
}

#[test]
fn collecting_feedback_shows_the_entry_with_the_reference_texts() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let (_, grid) = run_app_shown(&mut app, |app, _| {
        app.state.plan_flow.set(plan_state(true));
    });
    let text = grid.text().join("\n");
    for expected in [
        "Update plan",
        "Describe what should change. Enter regenerates the plan.",
        "Update: ",
        "e.g. keep it to one file and add tests",
        "Esc to close · Enter to confirm",
    ] {
        assert!(text.contains(expected), "{expected:?} missing:\n{text}");
    }
}

#[test]
fn escape_in_the_feedback_entry_goes_back_to_the_plan_choices() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        app.state.plan_flow.set(plan_state(true));
        after(200, cx, |app, cx| press(app, cx, "\x1b"));
    });
    assert!(matches!(
        app.state.plan_flow.get(),
        ubume_core::session::plan_flow::PlanFlowState::AwaitingAction { .. }
    ));
}

#[test]
fn typing_in_the_feedback_entry_does_not_reach_the_prompt_composer() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let (_, grid) = run_app_shown(&mut app, |app, cx| {
        app.state.plan_flow.set(plan_state(true));
        after(200, cx, |app, cx| press(app, cx, "s"));
        after(300, cx, |app, cx| press(app, cx, "m"));
    });
    assert_eq!(draft(&app), "");
    assert!(
        grid.text().iter().any(|row| row.contains("Update: sm")),
        "{:#?}",
        grid.text()
    );
}

// ─── Rewind ──────────────────────────────────────────────────────────────────────────────

fn checkpoint() -> ubume_core::workspace::checkpoints::FileCheckpoint {
    ubume_json::from_str(
        r#"{"id":"cp1","turnId":1,"messageCount":0,"prompt":"p","before":{"files":{},"complete":true,"skipped":[]}}"#,
    )
    .expect("a checkpoint")
}

/// What a rewind answers when it is started with `prepare` having changed the application.
fn rewound(prepare: impl FnOnce(&mut App) + 'static) -> Result<(), String> {
    use std::cell::RefCell;
    use std::rc::Rc;
    use ubume_ui::panels::workbench_panel::RecoveryMode;
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let answer = Rc::new(RefCell::new(None));
    let kept = Rc::clone(&answer);
    run_app(&mut app, move |app, cx| {
        prepare(app);
        ubume_cli::app::input::use_workbench_actions::rewind(
            app,
            cx,
            checkpoint(),
            RecoveryMode::Both,
            Vec::new(),
        )
        .then(cx, move |_, _, result| *kept.borrow_mut() = Some(result));
    });
    answer.take().expect("the rewind answered")
}

#[test]
fn a_rewind_is_refused_while_a_run_is_going() {
    let answer = rewound(|app| app.state.active_run_id = Some(1));
    assert_eq!(
        answer,
        Err("Stop the current operation before rewinding.".to_string())
    );
}

#[test]
fn a_rewind_is_refused_while_a_submission_is_being_prepared() {
    let answer = rewound(|app| app.state.submission = true);
    assert_eq!(
        answer,
        Err("Stop the current operation before rewinding.".to_string())
    );
}

#[test]
fn a_rewind_without_a_conversation_is_refused() {
    let answer = rewound(|_| {});
    assert_eq!(answer, Err("No conversation to rewind.".to_string()));
}

// ─── Submission, which clears the composer through the run lifecycle ────────────────────

#[test]
fn enter_on_a_workbench_command_opens_the_workbench_and_clears_the_draft() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, _| {
            app.dispatch(SessionAction::SetInput {
                value: "/transcript".to_string(),
                cursor: None,
            });
        });
        after(200, cx, |app, cx| press(app, cx, "\r"));
    });
    assert_eq!(*app.state.screen.get(), Screen::WorkbenchPanel);
    assert_eq!(draft(&app), "");
}

#[test]
fn a_prompt_sent_while_a_run_is_going_waits_in_the_queue() {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, _| {
            app.state.active_run_id = Some(7);
            app.dispatch(SessionAction::SetInput {
                value: "then this".to_string(),
                cursor: None,
            });
        });
        after(200, cx, |app, cx| press(app, cx, "\r"));
    });
    assert_eq!(app.state.prompt_queue.items.len(), 1);
    assert_eq!(app.state.prompt_queue.items[0].display, "then this");
    assert_eq!(draft(&app), "");
}
