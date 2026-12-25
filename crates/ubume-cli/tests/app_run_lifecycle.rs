//! The run lifecycle's user-facing parts: Esc, copying the transcript, saving a plan, and the
//! refusals of a prompt that cannot start.

use std::sync::{Arc, Mutex};

use ubume_cli::app::App;
use ubume_cli::app::run::prompt_run_prep::PromptRunLifecycle;
use ubume_cli::app::run::use_prompt_run::start_prompt_run;
use ubume_cli::app::run::use_run_lifecycle::{handle_cancel, handle_copy, save_plan_file};
use ubume_core::Platform;
use ubume_core::config::settings::Mode;
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::plan_flow::{
    PlanFlowState, finish_plan_generation, start_plan_generation,
};
use ubume_core::session::types::{AssistantEvent, TimelineEvent, UserPromptEvent};

mod app_support;
use app_support::{app, host, run_app};

fn notices(app: &App) -> Vec<(String, String)> {
    app.session
        .drawn_static_events()
        .iter()
        .filter_map(|event| match event {
            TimelineEvent::System(notice) => Some((notice.title.clone(), notice.content.clone())),
            TimelineEvent::Error(notice) => Some((notice.title.clone(), notice.content.clone())),
            _ => None,
        })
        .collect()
}

fn dialogue() -> Vec<TimelineEvent> {
    vec![
        TimelineEvent::User(UserPromptEvent {
            id: 1,
            created_at: 1.0,
            prompt: "hi".to_string(),
            turn_id: 1,
        }),
        TimelineEvent::Assistant(AssistantEvent {
            id: 2,
            created_at: 2.0,
            content: "hello".to_string(),
            content_chunks: Vec::new(),
            turn_id: 1,
        }),
    ]
}

#[test]
fn copying_the_transcript_hands_it_to_the_clipboard_and_says_so() {
    // The system, whether its clipboard programs work, what is asked of them, the notice.
    let cases: [(Platform, bool, &[&str], &str); 4] = [
        (
            Platform::Darwin,
            true,
            &["pbcopy"],
            "Copied full conversation (1 turn) to clipboard via pbcopy",
        ),
        (
            Platform::Darwin,
            false,
            &["pbcopy"],
            "Clipboard unavailable: pbcopy failed",
        ),
        (
            Platform::Linux,
            true,
            &["xclip"],
            "Copied full conversation (1 turn) to clipboard via xclip",
        ),
        (
            Platform::Linux,
            false,
            &["xclip", "xsel"],
            "Sent full conversation (1 turn) to the terminal clipboard (OSC 52).",
        ),
    ];
    for (platform, works, programs, wanted) in cases {
        let sandbox = ubume_testkit::IsolatedEnv::new();
        let mut host = host(&sandbox);
        host.platform = platform;
        host.env.set("DISPLAY", ":0");
        let mut app = app(&host, &[]);
        let received: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let sink = Arc::clone(&received);
        run_app(&mut app, move |app, cx| {
            app.dispatch(SessionAction::ClearTranscript {
                seed_events: Some(dialogue()),
            });
            app.hooks.plan_flow.clipboard = Some(Arc::new(move |command, _args, text| {
                sink.lock()
                    .expect("sink")
                    .push((command.to_string(), text.to_string()));
                works
            }));
            handle_copy(app, cx);
        });
        let asked: Vec<(String, String)> = programs
            .iter()
            .map(|program| (program.to_string(), "You: hi\n\nUbume: hello".to_string()))
            .collect();
        assert_eq!(*received.lock().expect("sink"), asked);
        let notices = notices(&app);
        let (title, content) = notices.last().expect("a notice");
        assert_eq!(title, "Clipboard");
        assert!(content.starts_with(wanted), "{content}");
    }
}

#[test]
fn copying_an_empty_transcript_does_nothing() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    run_app(&mut app, handle_copy);
    assert!(notices(&app).is_empty());
}

#[test]
fn escape_on_a_plan_review_cancels_it_and_pauses_the_queue() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        let generating = start_plan_generation("Fix", Mode::Suggest);
        app.state
            .plan_flow
            .replace(finish_plan_generation(&generating, "The plan", None));
        // The key press comes in a later turn, after the review has been drawn.
        cx.next_turn(handle_cancel);
    });
    assert_eq!(*app.state.plan_flow.latest(), PlanFlowState::Idle);
    assert!(app.state.prompt_queue.paused);
    assert_eq!(
        notices(&app),
        [(
            "Plan review".to_string(),
            "Plan review canceled. No changes were made.".to_string()
        )]
    );
}

#[test]
fn a_plan_is_saved_to_a_file_and_the_path_returned() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let path = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&path);
    run_app(&mut app, move |app, cx| {
        *sink.lock().expect("sink") = save_plan_file(app, cx, "1. Do it.");
    });
    let path = path.lock().expect("path").clone().expect("a path");
    assert!(
        std::fs::read_to_string(path)
            .expect("the plan")
            .contains("1. Do it.")
    );
    assert!(notices(&app).is_empty());
}

#[test]
fn a_prompt_is_refused_while_another_run_is_active_without_a_notice() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let started = Arc::new(Mutex::new(true));
    let sink = Arc::clone(&started);
    run_app(&mut app, move |app, cx| {
        app.state.active_run_id = Some(5);
        *sink.lock().expect("sink") =
            start_prompt_run(app, cx, "hi", "hi", PromptRunLifecycle::default());
    });
    assert!(!*started.lock().expect("started"));
    assert!(notices(&app).is_empty());
}

/// A provider that answers every prompt with a fixed reply, from a thread of its own.
struct Echo;

impl ubume_core::providers::types::BackendProvider for Echo {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }
    fn label(&self) -> String {
        "Echo".to_string()
    }
    fn description(&self) -> String {
        String::new()
    }
    fn auth_state(&self) -> ubume_core::providers::types::BackendAuthState {
        ubume_core::providers::types::BackendAuthState::Delegated
    }
    fn auth_label(&self) -> String {
        String::new()
    }
    fn status_message(&self) -> String {
        String::new()
    }
    fn supports_models(&self, _model: &str) -> bool {
        true
    }
    fn run(
        &self,
        _prompt: &str,
        _options: ubume_core::providers::types::BackendRunOptions,
        handlers: ubume_core::providers::types::SharedRunHandlers,
    ) -> Option<ubume_core::cancel::CancelToken> {
        std::thread::spawn(move || {
            handlers.event(ubume_core::providers::types::ProviderEvent::Response(
                "Echoed.".to_string(),
            ));
        });
        Some(ubume_core::cancel::CancelToken::new())
    }
}

#[test]
fn a_prompt_runs_to_the_end_and_its_reply_reaches_the_transcript() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app_support::app_with_provider(&host, Some(Arc::new(Echo)));
    let started = Arc::new(Mutex::new(false));
    let sink = Arc::clone(&started);
    run_app(&mut app, move |app, cx| {
        *sink.lock().expect("sink") =
            start_prompt_run(app, cx, "say hi", "say hi", PromptRunLifecycle::default());
    });
    assert!(*started.lock().expect("started"));
    assert_eq!(app.state.active_run_id, None);
    let replies: Vec<String> = app
        .session
        .drawn_static_events()
        .iter()
        .filter_map(|event| match event {
            TimelineEvent::Assistant(reply) => Some(reply.full_content()),
            _ => None,
        })
        .collect();
    assert_eq!(replies, ["Echoed."]);
}
