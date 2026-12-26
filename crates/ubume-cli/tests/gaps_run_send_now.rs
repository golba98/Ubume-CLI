//! `/send-now`: steering a run that supports it, stopping and restarting one that does not,
//! a steer that is refused, a draft with attachments, and a cancel in between.

mod app_support;
mod gaps_run;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use app_support::{app_with_provider, prepared, run_app};
use gaps_run::{Scripted, after, notices, project, replies, submit, until};
use ubume_cli::app::App;
use ubume_cli::app::input::use_composer_editing::handle_register_paste;
use ubume_cli::app::input::use_workbench_actions::handle_send_now;
use ubume_cli::app::run::use_run_lifecycle::handle_cancel;
use ubume_core::latch::Latch;
use ubume_core::providers::types::{ProviderEvent, ProviderRunControl, Steer};
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::types::{RunStatus, TimelineEvent};
use ubume_ui::input::pasted_content::create_pasted_content_label;

fn streaming(app: &App) -> bool {
    app.state
        .active_run_capture
        .as_ref()
        .is_some_and(|capture| capture.text == "partial")
}

fn queued(app: &App, count: usize) -> bool {
    app.state.prompt_queue.items.len() == count
}

fn run_statuses(app: &App) -> Vec<RunStatus> {
    let session = app.session.latest();
    session
        .static_events
        .iter()
        .chain(&session.active_events)
        .filter_map(|event| match event {
            TimelineEvent::Run(run) => Some(run.status),
            _ => None,
        })
        .collect()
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

/// A provider whose first run reports `control` and streams until stopped or steered, and whose
/// later runs answer at once.
fn provider(steer: Option<Steer>, stopped: Latch, steered: Arc<AtomicBool>) -> Arc<Scripted> {
    provider_that(steer, stopped, steered, true)
}

/// [`provider`], which says it has stopped when canceled only if `auto_stop`.
fn provider_that(
    steer: Option<Steer>,
    stopped: Latch,
    steered: Arc<AtomicBool>,
    auto_stop: bool,
) -> Arc<Scripted> {
    Scripted::new(move |prompt, _, handlers, token| {
        if prompt != "first" {
            handlers.event(ProviderEvent::AssistantDelta("again".to_string()));
            handlers.event(ProviderEvent::Response("again".to_string()));
            return;
        }
        handlers.event(ProviderEvent::RunControl(ProviderRunControl {
            stopped: stopped.clone(),
            steer: steer.clone(),
        }));
        handlers.event(ProviderEvent::AssistantDelta("partial".to_string()));
        for _ in 0..1000 {
            if steered.load(Ordering::SeqCst) {
                handlers.event(ProviderEvent::Response("steered".to_string()));
                return;
            }
            if token.is_cancelled() {
                if auto_stop {
                    stopped.set();
                }
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    })
}

/// Starts "first", then queues "second" behind it, then runs `then`.
fn with_queued_prompt(
    cx: &mut ubume_cli::runtime::event_loop::Cx<App>,
    then: impl FnOnce(&mut App, &mut ubume_cli::runtime::event_loop::Cx<App>) + 'static,
) {
    after(100, cx, |app, cx| {
        submit(app, cx, "first");
        until(cx, streaming, |app, cx| {
            submit(app, cx, "second");
            until(cx, |app| queued(app, 1), then);
        });
    });
}

#[test]
fn a_steered_run_takes_the_draft_and_the_queue_without_being_stopped() {
    let (_sandbox, host) = prepared();
    project(&host);
    let taken: Arc<Mutex<Vec<String>>> = Arc::default();
    let steered = Arc::new(AtomicBool::new(false));
    let (sink, flag) = (Arc::clone(&taken), Arc::clone(&steered));
    let steer: Steer = Arc::new(move |text: &str| {
        sink.lock().expect("taken").push(text.to_string());
        flag.store(true, Ordering::SeqCst);
        true
    });
    let scripted = provider(Some(steer), Latch::new(), steered);
    let mut app = app_with_provider(&host, Some(scripted.clone()));
    run_app(&mut app, |_, cx| {
        with_queued_prompt(cx, |app, cx| {
            app.dispatch(SessionAction::SetInput {
                value: "third".to_string(),
                cursor: None,
            });
            handle_send_now(app, cx);
        });
    });
    assert_eq!(*taken.lock().expect("taken"), ["second\n\nthird"]);
    assert_eq!(scripted.prompts(), ["first"], "no second run started");
    assert!(app.state.prompt_queue.items.is_empty());
    assert!(!app.state.submission);
    assert_eq!(run_statuses(&app), [RunStatus::Completed]);
    assert_eq!(app.session.latest().input_value, "");
    assert!(notices(&app).is_empty(), "{:?}", notices(&app));
}

#[test]
fn a_run_that_cannot_be_steered_is_stopped_and_restarted_with_one_merged_prompt() {
    let (_sandbox, host) = prepared();
    project(&host);
    let scripted = provider(None, Latch::new(), Arc::default());
    let mut app = app_with_provider(&host, Some(scripted.clone()));
    run_app(&mut app, |_, cx| {
        with_queued_prompt(cx, |app, cx| {
            app.dispatch(SessionAction::SetInput {
                value: "third".to_string(),
                cursor: None,
            });
            handle_send_now(app, cx);
        });
    });
    assert_eq!(scripted.prompts(), ["first", "second\n\nthird"]);
    assert_eq!(*scripted.cancels.lock().expect("cancels"), 2);
    assert_eq!(
        run_statuses(&app),
        [RunStatus::Canceled, RunStatus::Completed]
    );
    assert_eq!(user_prompts(&app), ["first", "second\n\nthird"]);
    assert_eq!(replies(&app), ["partial", "again"]);
    assert!(app.state.prompt_queue.items.is_empty());
    assert!(app.state.prompt_queue.paused, "the cancel paused the queue");
    assert!(!app.state.submission);
    assert!(notices(&app).is_empty(), "{:?}", notices(&app));
}

#[test]
fn a_refused_steer_falls_back_to_the_restart() {
    let (_sandbox, host) = prepared();
    project(&host);
    let asked: Arc<Mutex<u32>> = Arc::default();
    let counter = Arc::clone(&asked);
    let steer: Steer = Arc::new(move |_| {
        *counter.lock().expect("asked") += 1;
        false
    });
    let scripted = provider(Some(steer), Latch::new(), Arc::default());
    let mut app = app_with_provider(&host, Some(scripted.clone()));
    run_app(&mut app, |_, cx| {
        with_queued_prompt(cx, handle_send_now);
    });
    assert_eq!(*asked.lock().expect("asked"), 1);
    assert_eq!(scripted.prompts(), ["first", "second"]);
    assert!(app.state.prompt_queue.items.is_empty());
}

#[test]
fn a_draft_with_a_paste_is_queued_with_the_text_expanded_and_shown_as_typed() {
    let (_sandbox, host) = prepared();
    project(&host);
    let scripted = provider(None, Latch::new(), Arc::default());
    let mut app = app_with_provider(&host, Some(scripted.clone()));
    let pasted = "line one\nline two\nline three\nline four".to_string();
    let label = create_pasted_content_label(&pasted);
    let (content, chip) = (pasted.clone(), label.clone());
    run_app(&mut app, move |_, cx| {
        after(100, cx, move |app, cx| {
            submit(app, cx, "first");
            until(cx, streaming, move |app, cx| {
                handle_register_paste(app, cx, chip.clone(), content);
                app.dispatch(SessionAction::SetInput {
                    value: format!("read {chip}"),
                    cursor: None,
                });
                handle_send_now(app, cx);
            });
        });
    });
    assert_eq!(
        scripted.prompts(),
        ["first", format!("read {pasted}").as_str()]
    );
    assert_eq!(
        user_prompts(&app),
        ["first".to_string(), format!("read {label}")]
    );
}

#[test]
fn a_draft_that_is_a_command_or_empty_queues_nothing() {
    let (_sandbox, host) = prepared();
    project(&host);
    let mut app = app_with_provider(&host, Some(Scripted::answering("x")));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            app.dispatch(SessionAction::SetInput {
                value: "/model".to_string(),
                cursor: None,
            });
            handle_send_now(app, cx);
        });
    });
    assert!(app.state.prompt_queue.items.is_empty());
    assert!(notices(&app).is_empty());
    assert_eq!(app.session.latest().input_value, "/model");
    assert!(!app.state.submission);
}

#[test]
fn a_cancel_while_the_old_run_stops_abandons_the_restart() {
    let (_sandbox, host) = prepared();
    project(&host);
    let stopped = Latch::new();
    let release = stopped.clone();
    let scripted = provider_that(None, stopped, Arc::default(), false);
    let mut app = app_with_provider(&host, Some(scripted.clone()));
    run_app(&mut app, move |_, cx| {
        with_queued_prompt(cx, move |app, cx| {
            handle_send_now(app, cx);
            // The old run is slow to stop; the user presses Escape meanwhile.
            after(500, cx, handle_cancel);
            after(1_000, cx, move |_, _| release.set());
        });
    });
    // Nothing started again, the prompt is still waiting, and the guard is given back.
    assert_eq!(scripted.prompts(), ["first"]);
    assert_eq!(app.state.prompt_queue.items.len(), 1);
    assert!(!app.state.submission);
    assert_eq!(app.state.active_run_id, None);
    assert!(notices(&app).is_empty(), "{:?}", notices(&app));
}

#[test]
fn send_now_is_ignored_while_a_submission_is_in_progress() {
    let (_sandbox, host) = prepared();
    project(&host);
    let mut app = app_with_provider(&host, Some(Scripted::answering("x")));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            app.state.submission = true;
            app.dispatch(SessionAction::SetInput {
                value: "draft".to_string(),
                cursor: None,
            });
            handle_send_now(app, cx);
        });
    });
    assert!(app.state.prompt_queue.items.is_empty());
    assert_eq!(app.session.latest().input_value, "draft");
}
