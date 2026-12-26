//! Hardening of the prompt paths that did not pass the gates of a typed prompt: an answer to the
//! assistant's question and `/send-now`. Outside paths are refused with the workspace-boundary
//! notice and nothing reaches a provider; in plan mode they go to read-only plan generation,
//! never to a running turn or a normal run.

mod app_support;
mod gaps_run;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use app_support::{app_with_provider, prepared, run_app};
use gaps_run::{Scripted, after, notices, project, submit, until};
use ubume_cli::app::App;
use ubume_cli::app::input::use_workbench_actions::handle_send_now;
use ubume_cli::app::run::use_run_lifecycle::handle_cancel;
use ubume_cli::app::settings::use_runtime_settings::update_runtime_config;
use ubume_cli::runtime::event_loop::Cx;
use ubume_core::config::runtime_types::{ResolvedApprovalPolicy, ResolvedSandboxMode};
use ubume_core::config::settings::Mode;
use ubume_core::latch::Latch;
use ubume_core::providers::types::{ProviderEvent, ProviderRunControl, Steer};
use ubume_core::session::plan_flow::PlanFlowState;

const OUTSIDE: &str = "write the notes to /etc/ubume-notes.txt";
const BOUNDARY: &str = "error: Workspace boundary";

fn streaming(app: &App) -> bool {
    app.state
        .active_run_capture
        .as_ref()
        .is_some_and(|capture| capture.text == "partial")
}

fn queued(app: &App, count: usize) -> bool {
    app.state.prompt_queue.items.len() == count
}

/// Keeps the application going until the plan is there. The test clock ends a test when no timer
/// and no work of the application is left, and it does not know that a provider is stopping.
fn until_the_plan_awaits_review(cx: &mut Cx<App>) {
    until(
        cx,
        |app| {
            matches!(
                app.state.plan_flow.get(),
                PlanFlowState::AwaitingAction { .. }
            )
        },
        |_, _| {},
    );
}

fn set_plan_mode(app: &mut App, on: bool) {
    update_runtime_config(app, |runtime| runtime.plan_mode = on);
}

/// A provider whose run of "first" streams until it is stopped, and whose control steers by
/// counting. Every other prompt is answered at once.
fn steerable(steered: Arc<AtomicU32>) -> (Arc<Scripted>, Latch) {
    let stopped = Latch::new();
    let latch = stopped.clone();
    let steer: Steer = Arc::new(move |_| {
        steered.fetch_add(1, Ordering::SeqCst);
        true
    });
    let provider = Scripted::new(move |prompt, _, handlers, token| {
        if prompt != "first" {
            handlers.event(ProviderEvent::AssistantDelta("again".to_string()));
            handlers.event(ProviderEvent::Response("again".to_string()));
            return;
        }
        handlers.event(ProviderEvent::RunControl(ProviderRunControl {
            stopped: latch.clone(),
            steer: Some(steer.clone()),
        }));
        handlers.event(ProviderEvent::AssistantDelta("partial".to_string()));
        gaps_run::wait_for_cancel(token);
        latch.set();
    });
    (provider, stopped)
}

#[test]
fn send_now_refuses_a_queue_that_names_an_outside_path_and_steers_nothing() {
    let (_sandbox, host) = prepared();
    project(&host);
    let steered = Arc::new(AtomicU32::new(0));
    let (provider, _) = steerable(Arc::clone(&steered));
    let mut app = app_with_provider(&host, Some(provider.clone()));
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let sink = Arc::clone(&seen);
    run_app(&mut app, move |_, cx| {
        after(100, cx, move |app, cx| {
            submit(app, cx, "first");
            until(cx, streaming, move |app, cx| {
                submit(app, cx, OUTSIDE);
                until(
                    cx,
                    |app| queued(app, 1),
                    move |app, cx| {
                        handle_send_now(app, cx);
                        after(300, cx, move |app, cx| {
                            *sink.lock().expect("seen") = notices(app);
                            handle_cancel(app, cx);
                        });
                    },
                );
            });
        });
    });
    let seen = seen.lock().expect("seen").clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].0, BOUNDARY);
    assert!(seen[0].1.contains("/etc/ubume-notes.txt"), "{}", seen[0].1);
    assert_eq!(steered.load(Ordering::SeqCst), 0, "nothing was steered");
    assert_eq!(provider.prompts(), ["first"], "no second run started");
    assert_eq!(app.state.prompt_queue.items.len(), 1, "the queue is kept");
    assert!(!app.state.submission);
}

#[test]
fn send_now_in_plan_mode_goes_to_read_only_plan_generation_and_is_never_steered() {
    let (_sandbox, host) = prepared();
    project(&host);
    let steered = Arc::new(AtomicU32::new(0));
    let (provider, _) = steerable(Arc::clone(&steered));
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            submit(app, cx, "first");
            until(cx, streaming, |app, cx| {
                submit(app, cx, "second");
                until(
                    cx,
                    |app| queued(app, 1),
                    |app, cx| {
                        set_plan_mode(app, true);
                        after(100, cx, |app, cx| {
                            handle_send_now(app, cx);
                            until_the_plan_awaits_review(cx);
                        });
                    },
                );
            });
        });
    });
    assert_eq!(steered.load(Ordering::SeqCst), 0, "plan mode never steers");
    let calls = provider.calls.lock().expect("calls").clone();
    assert_eq!(calls.len(), 2, "{:?}", provider.prompts());
    assert_ne!(calls[1].prompt, "second", "a planning prompt was sent");
    assert!(calls[1].prompt.contains("second"), "{}", calls[1].prompt);
    let policy = &calls[1].options.runtime.policy;
    assert_eq!(policy.sandbox_mode, ResolvedSandboxMode::ReadOnly);
    assert_eq!(policy.approval_policy, ResolvedApprovalPolicy::Untrusted);
    assert!(
        matches!(
            app.state.plan_flow.get(),
            PlanFlowState::AwaitingAction { .. }
        ),
        "the plan awaits review"
    );
    assert!(app.state.prompt_queue.items.is_empty());
    assert!(!app.state.submission);
}

#[test]
fn send_now_plans_for_the_mode_it_was_pressed_in() {
    let (_sandbox, host) = prepared();
    project(&host);
    // The first run stops only when the test lets it, after the mode has changed.
    let may_stop = Latch::new();
    let stopped = Latch::new();
    let provider = Scripted::new({
        let may_stop = may_stop.clone();
        move |prompt, _, handlers, token| {
            if prompt != "first" {
                handlers.event(ProviderEvent::Response("a plan".to_string()));
                return;
            }
            handlers.event(ProviderEvent::RunControl(ProviderRunControl {
                stopped: stopped.clone(),
                steer: None,
            }));
            handlers.event(ProviderEvent::AssistantDelta("partial".to_string()));
            gaps_run::wait_for_cancel(token);
            may_stop.wait();
            stopped.set();
        }
    });
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, move |_, cx| {
        after(100, cx, |app, cx| {
            submit(app, cx, "first");
            until(cx, streaming, |app, cx| {
                submit(app, cx, "second");
                until(
                    cx,
                    |app| queued(app, 1),
                    |app, cx| {
                        update_runtime_config(app, |runtime| {
                            runtime.plan_mode = true;
                            runtime.mode = Mode::AutoEdit;
                        });
                        after(100, cx, |app, cx| {
                            handle_send_now(app, cx);
                            update_runtime_config(app, |runtime| runtime.mode = Mode::FullAuto);
                            until(
                                cx,
                                |app| app.derived.runtime().mode == Mode::FullAuto,
                                move |app, cx| {
                                    assert!(app.state.submission, "the old run is stopping");
                                    may_stop.set();
                                    until_the_plan_awaits_review(cx);
                                },
                            );
                        });
                    },
                );
            });
        });
    });
    assert_eq!(provider.calls.lock().expect("calls").len(), 2);
    match app.state.plan_flow.get() {
        PlanFlowState::AwaitingAction { execution_mode, .. } => {
            assert_eq!(*execution_mode, Mode::AutoEdit);
        }
        other => panic!("the plan should await review: {other:?}"),
    }
}

#[test]
fn send_now_in_plan_mode_still_refuses_an_outside_path() {
    let (_sandbox, host) = prepared();
    project(&host);
    let steered = Arc::new(AtomicU32::new(0));
    let (provider, _) = steerable(Arc::clone(&steered));
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            submit(app, cx, "first");
            until(cx, streaming, |app, cx| {
                submit(app, cx, OUTSIDE);
                until(
                    cx,
                    |app| queued(app, 1),
                    |app, cx| {
                        set_plan_mode(app, true);
                        after(100, cx, |app, cx| {
                            handle_send_now(app, cx);
                            after(300, cx, handle_cancel);
                        });
                    },
                );
            });
        });
    });
    assert_eq!(provider.prompts(), ["first"]);
    assert_eq!(steered.load(Ordering::SeqCst), 0);
    assert!(
        notices(&app).iter().any(|(title, _)| title == BOUNDARY),
        "{:?}",
        notices(&app)
    );
    assert!(matches!(app.state.plan_flow.get(), PlanFlowState::Idle));
}

#[test]
fn send_now_steers_the_sanitized_merged_prompt_outside_plan_mode() {
    let (_sandbox, host) = prepared();
    project(&host);
    let taken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&taken);
    let stopped = Latch::new();
    let latch = stopped.clone();
    let steer: Steer = Arc::new(move |text| {
        sink.lock().expect("taken").push(text.to_string());
        true
    });
    let provider = Scripted::new(move |_, _, handlers, token| {
        handlers.event(ProviderEvent::RunControl(ProviderRunControl {
            stopped: latch.clone(),
            steer: Some(steer.clone()),
        }));
        handlers.event(ProviderEvent::AssistantDelta("partial".to_string()));
        gaps_run::wait_for_cancel(token);
        latch.set();
    });
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| {
            submit(app, cx, "first");
            until(cx, streaming, |app, cx| {
                submit(app, cx, "second");
                until(
                    cx,
                    |app| queued(app, 1),
                    |app, cx| {
                        handle_send_now(app, cx);
                        after(300, cx, handle_cancel);
                    },
                );
            });
        });
    });
    assert_eq!(*taken.lock().expect("taken"), ["second"]);
    assert_eq!(provider.prompts(), ["first"]);
    assert!(app.state.prompt_queue.items.is_empty());
}

// ─── Answers to the assistant's question ────────────────────────────────────────────────

const ASKS: &str =
    "Done so far.\n====\n[ACTION REQUIRED]\nVerification Question:\nWhich colour?\n====";

/// A provider that asks a question for "first" and answers everything else.
fn asking() -> Arc<Scripted> {
    Scripted::new(|prompt, _, handlers, _| {
        let reply = if prompt == "first" { ASKS } else { "ok" };
        handlers.event(ProviderEvent::Response(reply.to_string()));
    })
}

fn awaiting(app: &App) -> bool {
    matches!(
        app.session.latest().ui_state,
        ubume_core::session::types::UiState::AwaitingUserAction { .. }
    ) && app.state.active_run_id.is_none()
}

fn answer_with(
    host: &ubume_core::Host,
    provider: &Arc<Scripted>,
    prepare: impl Fn(&mut App) + Copy + 'static,
    answer: &'static str,
) -> App {
    let mut app = app_with_provider(host, Some(provider.clone()));
    run_app(&mut app, move |_, cx| {
        after(100, cx, move |app, cx| {
            submit(app, cx, "first");
            until(cx, awaiting, move |app, cx| {
                prepare(app);
                after(100, cx, move |app, cx| submit(app, cx, answer));
            });
        });
    });
    app
}

#[test]
fn an_answer_naming_an_outside_path_is_refused_and_no_run_starts() {
    let (_sandbox, host) = prepared();
    project(&host);
    // Importing is off, so the boundary refuses instead of asking.
    let provider = asking();
    let app = answer_with(
        &host,
        &provider,
        |app| {
            let mut config = app.state.base_layered_config.latest().clone();
            config.runtime.policy.allow_external_file_import = false;
            app.state.base_layered_config.set(config);
        },
        OUTSIDE,
    );
    assert_eq!(provider.prompts(), ["first"], "the answer never ran");
    let found = notices(&app);
    assert!(
        found.iter().any(|(title, _)| title == BOUNDARY),
        "{found:?}"
    );
    assert!(app.state.pending_import.get().is_none());
}

#[test]
fn an_answer_naming_an_outside_path_asks_to_import_it_when_importing_is_allowed() {
    let (_sandbox, host) = prepared();
    project(&host);
    let provider = asking();
    let app = answer_with(&host, &provider, |_| {}, OUTSIDE);
    assert_eq!(provider.prompts(), ["first"], "the answer never ran");
    let pending = app.state.pending_import.get().clone().expect("a question");
    assert!(pending.provider_prompt.starts_with("You are continuing"));
    assert_eq!(pending.prompt, OUTSIDE);
}

#[test]
fn an_answer_in_plan_mode_goes_to_plan_generation_not_a_normal_run() {
    let (_sandbox, host) = prepared();
    project(&host);
    let provider = asking();
    let app = answer_with(&host, &provider, |app| set_plan_mode(app, true), "blue");
    let calls = provider.calls.lock().expect("calls").clone();
    assert_eq!(calls.len(), 2, "{:?}", provider.prompts());
    // A planning prompt wraps the follow-up, which is not sent as it is.
    assert!(
        calls[1].prompt.contains("Which colour?"),
        "{}",
        calls[1].prompt
    );
    assert!(calls[1].prompt.contains("blue"), "{}", calls[1].prompt);
    assert!(
        !calls[1]
            .prompt
            .starts_with("You are continuing an earlier task"),
        "{}",
        calls[1].prompt
    );
    assert_eq!(
        calls[1].options.runtime.policy.sandbox_mode,
        ResolvedSandboxMode::ReadOnly
    );
    assert!(
        matches!(
            app.state.plan_flow.get(),
            PlanFlowState::AwaitingAction { .. }
        ),
        "the plan awaits review"
    );
}

#[test]
fn an_ordinary_answer_resumes_the_turn_as_before() {
    let (_sandbox, host) = prepared();
    project(&host);
    let provider = asking();
    let app = answer_with(&host, &provider, |_| {}, "blue");
    let prompts = provider.prompts();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(
        prompts[1].starts_with("You are continuing an earlier task"),
        "{}",
        prompts[1]
    );
    assert!(prompts[1].contains("blue"));
    assert!(matches!(app.state.plan_flow.get(), PlanFlowState::Idle));
    assert!(notices(&app).is_empty(), "{:?}", notices(&app));
}
