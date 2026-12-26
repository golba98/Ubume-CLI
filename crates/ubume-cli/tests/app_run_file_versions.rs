//! A run whose provider names the file it edited but not the lines: the row gets them from the
//! run's checkpoint before the finished turn is written.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use ubume_cli::app::App;
use ubume_cli::app::run::prompt_run_prep::PromptRunLifecycle;
use ubume_cli::app::run::provider_run_session::{
    ProviderRunPlan, ProviderSessions, handle_event, start_provider_run_session,
};
use ubume_cli::app::run::use_run_lifecycle::{cancel_active_run, handle_cancel, handle_quit};
use ubume_cli::app::state::app_state::{ActiveRunTiming, RunCapture};
use ubume_cli::runtime::event_loop::{Cx, Poster};
use ubume_core::cancel::CancelToken;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::config::settings::Mode;
use ubume_core::env::Platform;
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use ubume_core::providers::types::{
    BackendAuthState, BackendProvider, BackendRunOptions, ProviderEvent, SharedRunHandlers,
};
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::chat_lifecycle::{RunEventParams, create_run_event};
use ubume_core::session::prompt_run_timing::create_prompt_run_timing;
use ubume_core::session::tool_details::{ToolChange, ToolDetails, ToolKind};
use ubume_core::session::types::{
    RunEvent, RunStatus, RunToolActivity, TimelineEvent, ToolStatus, UserPromptEvent,
};
use ubume_core::workspace::conversation_store::ConversationRoute;
use ubume_testkit::IsolatedEnv;

mod app_support;
use app_support::{app_at, host, run_app, start_time, write};

const RUN_ID: i64 = 7001;
const TURN_ID: i64 = 7002;

/// What a provider does with its turn: edit files and report it.
type Script = Box<dyn Fn(&Turn) + Send + Sync>;

/// What a script works with.
struct Turn<'a> {
    project: &'a str,
    handlers: &'a SharedRunHandlers,
    /// Queues work behind everything reported so far, ahead of any thread's result.
    later: &'a Poster<App>,
}

impl Turn<'_> {
    fn write(&self, name: &str, text: &str) {
        write(&format!("{}/{name}", self.project), text);
    }

    fn report(&self, id: &str, status: ToolStatus, changes: Vec<ToolChange>) {
        self.handlers.event(report(id, status, changes));
    }

    fn answer(&self) {
        self.handlers
            .event(ProviderEvent::Response("Done.".to_string()));
    }

    /// Changes one line of `a.txt`, naming the file only while the edit runs.
    fn edit(&self) {
        self.report("edit-1", ToolStatus::Running, said("a.txt"));
        self.write("a.txt", "one\nTWO\n");
        self.report("edit-1", ToolStatus::Completed, Vec::new());
    }
}

struct Editor {
    project: String,
    script: Script,
    later: Poster<App>,
}

fn report(id: &str, status: ToolStatus, changes: Vec<ToolChange>) -> ProviderEvent {
    ProviderEvent::ToolActivity(RunToolActivity {
        authorization: None,
        id: id.to_string(),
        command: "Edit".to_string(),
        status,
        started_at: 0.0,
        completed_at: ubume_json::Tri::Absent,
        summary: ubume_json::Tri::Absent,
        output: None,
        output_truncated: None,
        stream_seq: None,
        details: Box::new(ToolDetails {
            changes,
            ..ToolDetails::default()
        }),
    })
}

fn said(path: &str) -> Vec<ToolChange> {
    vec![ToolChange::unknown(path, ToolKind::Edit)]
}

fn route() -> ProviderRoute {
    ProviderRoute {
        provider_id: ProviderId::Google,
        model_id: "model-x".to_string(),
        backend_kind: ProviderBackendKind::CodexCliAuth,
        reasoning: None,
        local_backend: None,
    }
}

impl BackendProvider for Editor {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }
    fn label(&self) -> String {
        "Editor".to_string()
    }
    fn description(&self) -> String {
        String::new()
    }
    fn auth_state(&self) -> BackendAuthState {
        BackendAuthState::Delegated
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
        _options: BackendRunOptions,
        handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        (self.script)(&Turn {
            project: &self.project,
            handlers: &handlers,
            later: &self.later,
        });
        Some(CancelToken::new())
    }
}

/// Takes a comparison in place of its thread.
type Hold = Rc<dyn Fn(Comparison)>;
type Comparison = Box<dyn FnOnce(&mut App, &mut Cx<App>)>;

/// Runs one turn of a provider that does what `script` says.
fn start(script: impl Fn(&Turn) + Send + Sync + 'static) -> (IsolatedEnv, App) {
    start_holding(None, script)
}

fn start_holding(
    hold: Option<Hold>,
    script: impl Fn(&Turn) + Send + Sync + 'static,
) -> (IsolatedEnv, App) {
    let sandbox = IsolatedEnv::new();
    let host = host(&sandbox);
    let project = format!("{}/project", sandbox.root().display());
    write(&format!("{project}/a.txt"), "one\ntwo\n");
    write(&format!("{project}/b.txt"), "one\n");
    let time = start_time();
    let mut app = app_at(&host, &[], &time);
    run_app(&mut app, move |app, cx| {
        app.hooks.plan_flow.run.hold_comparisons = hold;
        let timing = create_prompt_run_timing(&*app.services.clock);
        let runtime = resolve_runtime_config(&default_runtime_config(), Platform::current());
        let conversation = app
            .state
            .conversation_store
            .create_conversation(ConversationRoute::default())
            .expect("a conversation");
        app.state.active_conversation = Some(conversation);
        app.state.active_run_id = Some(RUN_ID);
        app.state.active_turn_id = Some(TURN_ID);
        app.state.active_run_capture = Some(RunCapture {
            run_id: RUN_ID,
            ..RunCapture::default()
        });
        app.state.active_run_timing = Some(ActiveRunTiming {
            run_id: RUN_ID,
            turn_id: TURN_ID,
            timing,
        });
        let run_event = create_run_event(
            RunEventParams {
                id: RUN_ID,
                backend_id: "codex-subprocess".to_string(),
                backend_label: "Editor".to_string(),
                runtime: runtime.clone(),
                prompt: "prompt".to_string(),
                turn_id: TURN_ID,
                started_at_ms: Some(timing.submit_epoch_ms),
                approved_plan: None,
                response_presentation: None,
            },
            &*app.services.clock,
        );
        app.dispatch(SessionAction::SubmitPromptRun {
            history_value: None,
            preserve_input: false,
            turn_id: TURN_ID,
            run_id: RUN_ID,
            events: vec![
                TimelineEvent::User(UserPromptEvent {
                    id: RUN_ID - 1,
                    created_at: timing.submit_epoch_ms,
                    prompt: "prompt".to_string(),
                    turn_id: TURN_ID,
                }),
                TimelineEvent::Run(Box::new(run_event)),
            ],
        });
        let provider: Arc<dyn BackendProvider> = Arc::new(Editor {
            project,
            script: Box::new(script),
            later: cx.poster(),
        });
        start_provider_run_session(
            app,
            cx,
            ProviderRunPlan {
                run_id: RUN_ID,
                turn_id: TURN_ID,
                route: route(),
                lifecycle: PromptRunLifecycle::default(),
                submit_timing: timing,
                safe_display_prompt: "prompt".to_string(),
                safe_provider_prompt: "prompt".to_string(),
                runtime_for_turn: runtime,
                fast_cleanup_run: false,
                effective_mode: Mode::Suggest,
                conversation_history: Vec::new(),
                image_attachments: Vec::new(),
                model_connection: "connection".to_string(),
                model_revision: 0,
                provider,
                sessions: ProviderSessions::new(),
                provider_workspace_config: ProviderWorkspaceConfig::default(),
                project_instructions: None,
            },
        );
    });

    (sandbox, app)
}

fn finished_run(app: &App) -> RunEvent {
    assert_eq!(app.state.active_run_id, None, "the run has ended");
    let events = &app.session.latest().static_events;
    let run = events.iter().find_map(|event| match event {
        TimelineEvent::Run(run) => Some((**run).clone()),
        _ => None,
    });
    run.expect("a finished run")
}

/// The changes of each call as the finished turn holds them.
fn changes(app: &App) -> Vec<Vec<ToolChange>> {
    let calls = finished_run(app).tool_activities;
    calls.into_iter().map(|call| call.details.changes).collect()
}

fn counts(change: &ToolChange) -> (Option<u64>, Option<u64>) {
    (change.added, change.removed)
}

#[test]
fn the_finished_turn_shows_the_lines_an_edit_changed() {
    for fails in [false, true] {
        let (_sandbox, app) = start(move |turn| {
            turn.edit();
            if fails {
                turn.handlers.event(ProviderEvent::Error {
                    message: "It broke.".to_string(),
                    raw_output: None,
                    failure: None,
                });
            } else {
                turn.answer();
            }
        });
        let change = &changes(&app)[0][0];
        assert_eq!(counts(change), (Some(1), Some(1)));
        assert_eq!(change.lines.len(), 3);
    }
}

#[test]
fn two_edits_of_one_file_reported_together_count_its_lines_once() {
    let (_sandbox, app) = start(|turn| {
        turn.write("a.txt", "ONE\ntwo\n");
        turn.write("a.txt", "ONE\nTWO\n");
        turn.report("edit-1", ToolStatus::Completed, said("a.txt"));
        turn.report("edit-2", ToolStatus::Completed, said("a.txt"));
        turn.answer();
    });
    let calls = changes(&app);
    assert_eq!(calls[0], said("a.txt"));
    assert_eq!(counts(&calls[1][0]), (Some(2), Some(2)));
}

#[test]
fn two_edits_that_said_their_lines_keep_them_when_reported_together() {
    let told = |text: &str| {
        let change = ToolChange::between("a.txt", Some("old"), Some(text));
        vec![change.without_numbers()]
    };
    let (_sandbox, app) = start(move |turn| {
        turn.write("a.txt", "ONE\nTWO\n");
        turn.report("edit-1", ToolStatus::Completed, told("first"));
        turn.report("edit-2", ToolStatus::Completed, told("second"));
        turn.answer();
    });
    assert_eq!(changes(&app), [told("first"), told("second")]);
}

#[test]
fn a_later_report_of_the_edit_keeps_the_lines_found() {
    let (_sandbox, app) = start(|turn| {
        turn.edit();
        turn.write("b.txt", "two\n");
        // A timer fires only once no thread is comparing.
        turn.later.post(|_, cx| {
            cx.set_timeout(Duration::from_secs(1), |app, cx| {
                let both = [said("a.txt"), said("b.txt")].concat();
                for event in [
                    report("edit-1", ToolStatus::Completed, both),
                    ProviderEvent::Response("Done.".to_string()),
                ] {
                    handle_event(app, cx, RUN_ID, &route(), event);
                }
            });
        });
    });
    let call = &changes(&app)[0];
    assert_eq!(call.len(), 2);
    assert_eq!(counts(&call[0]), (Some(1), Some(1)));
    assert_eq!(call[1], said("b.txt")[0]);
}

#[test]
fn a_second_report_with_more_files_during_the_comparison_keeps_them_all() {
    let (_sandbox, app) = start(|turn| {
        turn.edit();
        let both = [said("a.txt"), said("b.txt")].concat();
        turn.report("edit-1", ToolStatus::Completed, both);
        turn.answer();
    });
    let call = &changes(&app)[0];
    assert_eq!(call.len(), 2);
    assert_eq!(counts(&call[0]), (Some(1), Some(1)));
}

#[test]
fn escape_or_quit_while_the_end_waits_for_a_comparison_keeps_the_answer() {
    for quit in [false, true] {
        let (_sandbox, app) = start(move |turn| {
            turn.edit();
            turn.answer();
            turn.later.post(move |app, cx| {
                if quit {
                    handle_quit(app, cx);
                } else {
                    handle_cancel(app, cx);
                }
            });
        });
        assert_eq!(finished_run(&app).status, RunStatus::Completed, "{quit}");
    }
}

#[test]
fn a_cancelled_run_gets_no_late_change() {
    let (_sandbox, app) = start(|turn| {
        turn.edit();
        turn.later.post(|app, cx| {
            cancel_active_run(app, cx, true);
        });
    });
    assert_eq!(changes(&app)[0], said("a.txt"));
}

#[test]
fn a_comparison_that_never_comes_back_holds_the_end_for_five_seconds() {
    let held: Rc<RefCell<Vec<Comparison>>> = Rc::default();
    let taken = Rc::clone(&held);
    let hold: Hold = Rc::new(move |comparison| taken.borrow_mut().push(comparison));
    let (_sandbox, mut app) = start_holding(Some(hold), |turn| {
        turn.edit();
        turn.answer();
    });
    let run = finished_run(&app);
    assert_eq!(run.status, RunStatus::Completed);
    let waited = run.duration_ms.unwrap_or(0.0);
    assert!((5000.0..6000.0).contains(&waited), "{waited}");
    assert_eq!(changes(&app)[0], said("a.txt"));

    // It comes back after all: the written turn stays as it is.
    let late = held.borrow_mut().pop().expect("a comparison");
    run_app(&mut app, move |app, cx| late(app, cx));
    assert_eq!(changes(&app)[0], said("a.txt"));
}
