//! A run whose provider names the file it edited but not the lines: the row gets them from the
//! run's checkpoint before the finished turn is written.

use std::sync::Arc;
use std::time::Duration;

use ubume_cli::app::App;
use ubume_cli::app::run::prompt_run_prep::PromptRunLifecycle;
use ubume_cli::app::run::provider_run_session::{
    ProviderRunPlan, ProviderSessions, handle_event, start_provider_run_session,
};
use ubume_cli::app::run::use_run_lifecycle::cancel_active_run;
use ubume_cli::app::state::app_state::{ActiveRunTiming, RunCapture};
use ubume_cli::runtime::event_loop::Poster;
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
use ubume_core::session::types::{RunToolActivity, TimelineEvent, ToolStatus, UserPromptEvent};
use ubume_core::workspace::conversation_store::ConversationRoute;
use ubume_testkit::IsolatedEnv;

mod app_support;
use app_support::{app_at, host, run_app, start_time, write};

const RUN_ID: i64 = 7001;
const TURN_ID: i64 = 7002;

/// What follows the reported edit.
#[derive(Clone, Copy, PartialEq)]
enum End {
    Answer,
    Failure,
    /// Cancelled before the comparison can report.
    Cancel,
    /// A second report of the edit once it is compared, then the answer.
    LaterReport,
}

/// A provider that edits one file and names it without the lines, only while the edit runs.
struct Editor {
    file: String,
    end: End,
    later: Poster<App>,
}

fn report(status: ToolStatus, changes: Vec<ToolChange>) -> ProviderEvent {
    ProviderEvent::ToolActivity(RunToolActivity {
        authorization: None,
        id: "edit-1".to_string(),
        command: "Edit a.txt".to_string(),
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

fn said() -> Vec<ToolChange> {
    vec![ToolChange::unknown("a.txt", ToolKind::Edit)]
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
        handlers.event(report(ToolStatus::Running, said()));
        write(&self.file, "one\nTWO\n");
        handlers.event(report(ToolStatus::Completed, Vec::new()));
        match self.end {
            End::Answer => handlers.event(ProviderEvent::Response("Done.".to_string())),
            End::Failure => handlers.event(ProviderEvent::Error {
                message: "It broke.".to_string(),
                raw_output: None,
                failure: None,
            }),
            // Queued before the comparison's own result can be.
            End::Cancel => self.later.post(|app, cx| {
                cancel_active_run(app, cx, true);
            }),
            // A timer fires only once no thread is comparing.
            End::LaterReport => self.later.post(|_, cx| {
                cx.set_timeout(Duration::from_secs(1), |app, cx| {
                    for event in [
                        report(ToolStatus::Completed, said()),
                        ProviderEvent::Response("Done.".to_string()),
                    ] {
                        handle_event(app, cx, RUN_ID, &route(), event);
                    }
                });
            }),
        }
        Some(CancelToken::new())
    }
}

/// Starts a turn that ends as `end` says.
fn start(end: End) -> (IsolatedEnv, App) {
    let sandbox = IsolatedEnv::new();
    let host = host(&sandbox);
    let file = format!("{}/project/a.txt", sandbox.root().display());
    write(&file, "one\ntwo\n");
    let time = start_time();
    let mut app = app_at(&host, &[], &time);
    run_app(&mut app, move |app, cx| {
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
            file,
            end,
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

/// The edit's change as the finished turn holds it.
fn finished_change(app: &App) -> ToolChange {
    assert_eq!(app.state.active_run_id, None, "the run has ended");
    let run = app
        .session
        .latest()
        .static_events
        .iter()
        .find_map(|event| match event {
            TimelineEvent::Run(run) => Some(run.clone()),
            _ => None,
        })
        .expect("a finished run");
    run.tool_activities[0].details.changes[0].clone()
}

#[test]
fn the_finished_turn_shows_the_lines_an_edit_changed() {
    for end in [End::Answer, End::Failure] {
        let (_sandbox, app) = start(end);
        let change = finished_change(&app);
        assert_eq!((change.added, change.removed), (Some(1), Some(1)));
        assert_eq!(change.lines.len(), 3);
    }
}

#[test]
fn a_later_report_of_the_edit_keeps_the_lines_found() {
    let (_sandbox, app) = start(End::LaterReport);
    assert_eq!(finished_change(&app).added, Some(1));
}

#[test]
fn a_cancelled_run_gets_no_late_change() {
    let (_sandbox, app) = start(End::Cancel);
    assert_eq!(finished_change(&app), said()[0]);
}
