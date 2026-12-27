//! The live updates of a provider run: `golden/cli/app_run_session.json` replayed. Scripted
//! provider event streams, several thousand events each, go through the real
//! `start_provider_run_session` on a clock the test moves, and the actions the run writes to
//! the session are compared, with their times, to those of the reference.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use ubume_cli::app::App;
use ubume_cli::app::run::prompt_run_prep::PromptRunLifecycle;
use ubume_cli::app::run::provider_run_session::{
    Finalizer, ProviderRunPlan, ProviderSessions, handle_event, start_provider_run_session,
};
use ubume_cli::app::run::use_run_lifecycle::RunResult;
use ubume_cli::app::state::app_state::{ActiveRunTiming, RunCapture};
use ubume_core::cancel::CancelToken;
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::config::settings::Mode;
use ubume_core::env::Platform;
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use ubume_core::providers::types::{
    BackendAuthState, BackendProgressUpdate, BackendProvider, BackendRunOptions, ProviderEvent,
    SharedRunHandlers,
};
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::chat_lifecycle::{RunEventParams, create_run_event};
use ubume_core::session::prompt_run_timing::create_prompt_run_timing;
use ubume_core::session::types::{
    ExternalCliStatus, ResponsePresentation, RunStatus, RunToolActivity, TimelineEvent,
    UserPromptEvent,
};
use ubume_json::{Number, Value, json, to_value};
use ubume_testkit::{Report, load_golden};

mod app_support;
use app_support::{app_at, host, run_app, start_time, write};

const RUN_ID: i64 = 7001;
const TURN_ID: i64 = 7002;

#[derive(Deserialize)]
struct ScriptEvent {
    t: f64,
    kind: String,
    chunk: Option<String>,
    update: Option<BackendProgressUpdate>,
    activity: Option<RunToolActivity>,
    response: Option<String>,
    text: Option<String>,
    message: Option<String>,
    #[serde(rename = "rawOutput")]
    raw_output: Option<String>,
}

impl ScriptEvent {
    fn event(&self) -> ProviderEvent {
        match self.kind.as_str() {
            "delta" => ProviderEvent::AssistantDelta(self.chunk.clone().unwrap_or_default()),
            "progress" => ProviderEvent::Progress(self.update.clone().expect("an update")),
            "tool" => ProviderEvent::ToolActivity(self.activity.clone().expect("an activity")),
            "final" => {
                ProviderEvent::FinalAnswerObserved(self.response.clone().unwrap_or_default())
            }
            "response" => ProviderEvent::Response(self.text.clone().unwrap_or_default()),
            "error" => ProviderEvent::Error {
                message: self.message.clone().unwrap_or_default(),
                raw_output: self.raw_output.clone(),
                failure: None,
            },
            other => panic!("unknown event kind {other}"),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scenario {
    name: String,
    presentation: Option<ResponsePresentation>,
    provider_id: ProviderId,
    cancel_at: Option<f64>,
    events: Vec<ScriptEvent>,
    actions: Vec<GoldenAction>,
}

#[derive(Deserialize)]
struct GoldenAction {
    t: f64,
    action: String,
    detail: Value,
}

#[derive(Deserialize)]
struct Golden {
    scenarios: Vec<Scenario>,
}

/// A numbers-as-doubles copy of a value, so `3000` and `3000.0` compare equal.
fn canon(value: &Value) -> Value {
    match value {
        Value::Number(number) => {
            Number::from_f64(number.as_f64().unwrap_or(0.0)).map_or(Value::Null, Value::Number)
        }
        Value::Array(items) => Value::Array(items.iter().map(canon).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), canon(v))).collect())
        }
        other => other.clone(),
    }
}

type Log = Arc<Mutex<Vec<(f64, String, Value)>>>;

/// A provider that only reports being stopped; the test feeds the events itself.
struct Silent {
    log: Log,
    clock: ManualClock,
    start: f64,
}

impl BackendProvider for Silent {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }
    fn label(&self) -> String {
        "Silent".to_string()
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
        _handlers: SharedRunHandlers,
    ) -> Option<CancelToken> {
        let token = CancelToken::new();
        let (log, clock, start) = (Arc::clone(&self.log), self.clock.clone(), self.start);
        token.on_cancel(move || {
            log.lock().expect("log").push((
                clock.now_ms() - start,
                "provider-stop".to_string(),
                Value::Null,
            ));
        });
        Some(token)
    }
}

/// Ends the run as the lifecycle does, without what the conversation adds.
fn finalizer() -> Finalizer {
    Rc::new(
        |app: &mut App, cx, run_id, _turn_id, _status: RunStatus, _result: RunResult| {
            if app.state.active_run_id != Some(run_id) {
                return false;
            }
            if let Some(flush) = app
                .state
                .final_flush
                .take_if(|flush| flush.run_id == run_id)
            {
                (flush.flush)(app, cx);
            }
            app.state.active_run_id = None;
            if let Some(cleanup) = app.state.cleanup.take() {
                cleanup(app, cx);
            }
            if let Some(mut lease) = app.state.workspace_lease.take() {
                let _ = lease.release();
            }
            true
        },
    )
}

/// What the feeder needs: the events still to come, where the run goes, when it is canceled
/// and where to note what happens.
struct Feed {
    queue: RefCell<VecDeque<ScriptEvent>>,
    route: ProviderRoute,
    log: Log,
    start: f64,
}

/// How long after the last event the application still runs: longer than any pending flush.
const AFTERMATH: Duration = Duration::from_secs(5);

/// Feeds the events one after another, each at its own time.
fn step(
    cx: &mut ubume_cli::runtime::event_loop::Cx<App>,
    feed: Rc<Feed>,
    last: f64,
    cancel_at: Option<f64>,
) {
    let Some(next_t) = feed.queue.borrow().front().map(|event| event.t) else {
        // The stand-in finalizer leaves the screen busy, whose clock would tick forever.
        cx.set_timeout(AFTERMATH, |_, cx| cx.exit(0));
        return;
    };
    if let Some(at) = cancel_at.filter(|at| next_t >= *at) {
        cx.set_timeout(Duration::from_secs_f64((at - last) / 1000.0), move |app, cx| {
            feed.log.lock().expect("log").push((
                app.services.clock.now_ms() - feed.start,
                "cancel".into(),
                Value::Null,
            ));
            let tap = app.hooks.plan_flow.run.tap.clone();
            if let Some(tap) = tap {
                tap(
                    app.services.clock.now_ms(),
                    "finalize",
                    json!({
                        "status": "canceled", "message": null, "response": null, "persistedResponse": null
                    }),
                );
            }
            finalizer()(app, cx, RUN_ID, TURN_ID, RunStatus::Canceled, RunResult::default());
            step(cx, feed, at, None);
        });
        return;
    }
    cx.set_timeout(
        Duration::from_secs_f64((next_t - last) / 1000.0),
        move |app, cx| {
            let event = feed.queue.borrow_mut().pop_front().expect("an event");
            handle_event(app, cx, RUN_ID, &feed.route, event.event());
            step(cx, feed, next_t, cancel_at);
        },
    );
}

/// Runs `scenario` and returns the tools the run captured for its saved message.
fn replay(scenario: &Scenario, report: &mut Report) -> Vec<String> {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    write(&format!("{}/project/.keep", sandbox.root().display()), "");
    let time = start_time();
    let start = time.now_ms();
    let mut app = app_at(&host, &[], &time);
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let route = ProviderRoute {
        provider_id: scenario.provider_id,
        model_id: "model-x".to_string(),
        backend_kind: ProviderBackendKind::CodexCliAuth,
        reasoning: None,
        local_backend: None,
    };
    let queue: RefCell<VecDeque<ScriptEvent>> = RefCell::new(
        scenario
            .events
            .iter()
            .map(|event| ScriptEvent {
                t: event.t,
                kind: event.kind.clone(),
                chunk: event.chunk.clone(),
                update: event.update.clone(),
                activity: event.activity.clone(),
                response: event.response.clone(),
                text: event.text.clone(),
                message: event.message.clone(),
                raw_output: event.raw_output.clone(),
            })
            .collect(),
    );
    let cancel_at = scenario.cancel_at;
    let presentation = scenario.presentation;
    let setup_log = Arc::clone(&log);
    let clock = time.clone();
    run_app(&mut app, move |app, cx| {
        let tap_log = Arc::clone(&setup_log);
        app.hooks.plan_flow.run.tap = Some(Rc::new(move |now, action, detail| {
            tap_log
                .lock()
                .expect("log")
                .push((now - start, action.to_string(), detail));
        }));
        app.hooks.plan_flow.run.finalizer = Some(finalizer());
        let timing = create_prompt_run_timing(&*app.services.clock);
        let lifecycle = PromptRunLifecycle {
            response_presentation: presentation,
            ..PromptRunLifecycle::default()
        };
        let runtime = resolve_runtime_config(&default_runtime_config(), Platform::current());
        app.state.active_run_id = Some(RUN_ID);
        app.state.active_turn_id = Some(TURN_ID);
        app.state.active_run_capture = Some(RunCapture {
            run_id: RUN_ID,
            text: String::new(),
            tools: Vec::new(),
            files: Vec::new(),
            generation_metadata: None,
        });
        app.state.active_run_timing = Some(ActiveRunTiming {
            run_id: RUN_ID,
            turn_id: TURN_ID,
            timing,
        });
        app.dispatch(SessionAction::SetExternalCliStatus(
            ExternalCliStatus::Starting,
        ));
        let run_event = create_run_event(
            RunEventParams {
                id: RUN_ID,
                backend_id: "codex-subprocess".to_string(),
                backend_label: "Silent".to_string(),
                runtime: runtime.clone(),
                prompt: "prompt".to_string(),
                turn_id: TURN_ID,
                started_at_ms: Some(timing.submit_epoch_ms),
                approved_plan: None,
                response_presentation: presentation,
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
        let provider: Arc<dyn BackendProvider> = Arc::new(Silent {
            log: Arc::clone(&setup_log),
            clock,
            start,
        });
        start_provider_run_session(
            app,
            cx,
            ProviderRunPlan {
                run_id: RUN_ID,
                turn_id: TURN_ID,
                route: route.clone(),
                lifecycle,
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
        let feed = Rc::new(Feed {
            queue,
            route,
            log: setup_log,
            start,
        });
        step(cx, feed, 0.0, cancel_at);
    });

    let got = log.lock().expect("log").clone();
    let name = &scenario.name;
    report.check(
        || format!("{name}: action count"),
        got.len(),
        scenario.actions.len(),
    );
    for (number, (got, want)) in got.iter().zip(&scenario.actions).enumerate() {
        report.check(
            || format!("{name}: action {number} name"),
            got.1.clone(),
            want.action.clone(),
        );
        report.check(
            || format!("{name}: action {number} ({}) time", want.action),
            got.0,
            want.t,
        );
        report.check(
            || format!("{name}: action {number} ({}) detail", want.action),
            canon(&got.2),
            canon(&want.detail),
        );
    }
    let _ = to_value(&0).ok();
    app.state
        .active_run_capture
        .iter()
        .flat_map(|capture| capture.tools.iter().map(|(_, command)| command.clone()))
        .collect()
}

#[test]
fn a_file_change_row_is_not_among_the_commands_run() {
    let tool = |id: &str, command: &str, kind: &str| {
        format!(
            r#"{{"t":1.0,"kind":"tool","activity":{{"id":"{id}","command":"{command}","status":"completed","startedAt":0.0,"details":{{"kind":"{kind}"}}}}}}"#
        )
    };
    let scenario: Scenario = ubume_json::from_str(&format!(
        r#"{{"name":"rows","providerId":"openai","events":[{},{}],"actions":[]}}"#,
        tool("c", "ls", "command"),
        tool("f", "Updated x", "edit"),
    ))
    .expect("a scenario");
    // Only the capture matters here, so the actions are not compared.
    assert_eq!(replay(&scenario, &mut Report::default()), ["ls"]);
}

#[test]
fn the_live_updates_of_scripted_runs_match_the_reference() {
    let golden: Golden = load_golden("cli", "app_run_session.json");
    let mut report = Report::default();
    for scenario in &golden.scenarios {
        replay(scenario, &mut report);
    }
    report.finish("app_run_session");
}
