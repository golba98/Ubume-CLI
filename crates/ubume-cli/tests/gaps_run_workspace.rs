//! The workspace side of a provider run, replayed against `golden/cli/gaps_run_workspace.json`:
//! the lease, the check for unfinished file recovery, the checkpoint before the run, the
//! baseline and the final poll that turn file changes into activity, a workspace another
//! process holds, a cancel before the provider starts, and what the provider's own reports
//! change in the conversation. The reference's `startProviderRunSession` ran the same scripts
//! on a virtual clock against real files in a throwaway folder.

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
    BackendAuthState, BackendProvider, BackendRunOptions, ProviderEvent, SharedRunHandlers,
};
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::chat_lifecycle::{RunEventParams, create_run_event};
use ubume_core::session::prompt_run_timing::create_prompt_run_timing;
use ubume_core::session::types::{ExternalCliStatus, RunStatus, TimelineEvent, UserPromptEvent};
use ubume_core::workspace::conversation_store::ConversationRecord;
use ubume_core::workspace::ownership::acquire_ownership;
use ubume_json::{Value, json};
use ubume_testkit::{Report, load_golden};

mod app_support;
mod gaps_run;
use app_support::{app_at, host, run_app, start_time, write};

const RUN_ID: i64 = 7001;
const TURN_ID: i64 = 7002;

#[derive(Deserialize, Clone)]
struct Step {
    t: f64,
    kind: String,
    path: Option<String>,
    text: Option<String>,
    name: Option<String>,
    args: Option<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scenario {
    name: String,
    provider_id: ProviderId,
    conversation: bool,
    busy: bool,
    cancel_before_start: bool,
    initial_files: std::collections::BTreeMap<String, String>,
    steps: Vec<Step>,
    actions: Vec<GoldenAction>,
    checkpoints: Value,
    active_checkpoint: Value,
    restored_file_boundary: Value,
    lease_held: bool,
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

type Log = Arc<Mutex<Vec<(f64, String, Value)>>>;

/// A provider that notes when it starts and stops.
struct Noting {
    log: Log,
    clock: ManualClock,
    start: f64,
}

impl BackendProvider for Noting {
    fn id(&self) -> &'static str {
        "codex-subprocess"
    }
    fn label(&self) -> String {
        "Noting".to_string()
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
        self.log.lock().expect("log").push((
            self.clock.now_ms() - self.start,
            "provider-start".to_string(),
            Value::Null,
        ));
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

fn event_of(name: &str, args: &[Value]) -> ProviderEvent {
    let arg = |index: usize| args.get(index).cloned().unwrap_or(Value::Null);
    fn parse<T: serde::de::DeserializeOwned>(value: &Value) -> T {
        ubume_json::from_str(&value.to_string()).expect("an argument")
    }
    match name {
        "onAssistantDelta" => ProviderEvent::AssistantDelta(arg(0).as_str().expect("text").into()),
        "onResponse" => ProviderEvent::Response(arg(0).as_str().expect("text").into()),
        "onLocalContextCheckpoint" => ProviderEvent::LocalContextCheckpoint(parse(&arg(0))),
        "onNativeSession" => ProviderEvent::NativeSession(parse(&arg(0))),
        "onLocalHarnessSession" => ProviderEvent::LocalHarnessSession {
            session: if arg(0).is_null() {
                None
            } else {
                Some(parse(&arg(0)))
            },
            session_id: arg(1).as_str().expect("id").to_string(),
        },
        "onContextUsage" => ProviderEvent::ContextUsage(parse(&arg(0))),
        "onGenerationMetadata" => ProviderEvent::GenerationMetadata(Box::new(parse(&arg(0)))),
        other => panic!("unknown event {other}"),
    }
}

/// Replaces the workspace folder by `<ws>`, as the reference's script did.
fn normalized(value: &impl serde::Serialize, workspace: &str) -> Value {
    let text = ubume_json::to_string(value)
        .expect("text")
        .replace(workspace, "<ws>");
    ubume_json::from_str(&text).expect("value")
}

/// The numbers of `value` as doubles, so `3000` and `3000.0` compare equal.
fn canon(value: &Value) -> Value {
    match value {
        Value::Number(number) => ubume_json::Number::from_f64(number.as_f64().unwrap_or(0.0))
            .map_or(Value::Null, Value::Number),
        Value::Array(items) => Value::Array(items.iter().map(canon).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), canon(v))).collect())
        }
        other => other.clone(),
    }
}

/// The actions of the golden that this test can see: the ones the run writes to the session,
/// the provider's start and stop, and the state after each report.
const COMPARED: [&str; 8] = [
    "SET_EXTERNAL_CLI_STATUS",
    "RUN_APPLY_LIVE_UPDATES",
    "RUN_MARK_FINAL_ANSWER_OBSERVED",
    "RUN_APPEND_ACTIVITY",
    "finalize",
    "provider-start",
    "provider-stop",
    "cancel",
];

/// What the application holds after a report, as the reference's script records it.
fn state_of(app: &App, workspace: &str) -> Value {
    let record = app
        .state
        .active_conversation
        .as_ref()
        .map_or(Value::Null, |record| {
            kept_of(&normalized(record, workspace))
        });
    let capture = app
        .state
        .active_run_capture
        .as_ref()
        .and_then(|capture| capture.generation_metadata.as_ref())
        .map_or(Value::Null, |metadata| normalized(metadata, workspace));
    json!({
        "conversation": record,
        "chars": *app.state.conversation_chars.latest(),
        "rollover": app.state.rollover_response_chars,
        "capture": capture,
    })
}

/// What the provider's reports change in a conversation: the application's own saves also
/// move its route and snapshot, which the reference's script did not run.
fn kept_of(record: &Value) -> Value {
    if record.is_null() {
        return Value::Null;
    }
    json!({
        "messages": record["messages"],
        "localContextCheckpoint": record["metadata"]["localContextCheckpoint"],
        "localHarnessSession": record["metadata"]["localHarnessSession"],
        "nativeSessions": record["metadata"]["nativeSessions"],
    })
}

/// The golden's state with its conversation, which the script wrote as text, read.
fn golden_state(detail: &Value) -> Value {
    let mut detail = detail.clone();
    if let Some(text) = detail["conversation"].as_str() {
        detail["conversation"] = kept_of(&ubume_json::from_str(text).expect("a record"));
    }
    detail
}

/// The text of a notice with the parts that depend on the machine named.
fn generic(text: &str, workspace: &str) -> String {
    let text = text.replace(workspace, "<ws>");
    match (text.find("(process "), text.find(") is running")) {
        (Some(from), Some(to)) => format!("{}(process PID on HOST{}", &text[..from], &text[to..]),
        _ => text,
    }
}

fn replay(scenario: &Scenario, report: &mut Report) {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let project = gaps_run::project(&host);
    for (path, text) in &scenario.initial_files {
        write(&format!("{project}/{path}"), text);
    }
    let time = start_time();
    let start = time.now_ms();
    let mut app = app_at(&host, &[], &time);
    let workspace = app.services.workspace_root.clone();
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let route = ProviderRoute {
        provider_id: scenario.provider_id,
        model_id: "model-x".to_string(),
        backend_kind: ProviderBackendKind::CodexCliAuth,
        reasoning: None,
        local_backend: None,
    };
    let record: Option<ConversationRecord> = scenario.conversation.then(|| {
        let text = json!({
            "metadata": {
                "version": 1, "id": "chat_fixed", "title": "Untitled conversation",
                "createdAt": "2025-12-06T05:46:40.000Z", "updatedAt": "2025-12-06T05:46:40.000Z",
                "providerId": "local", "modelId": "m", "backendKind": "local-openai",
                "messageCount": 1, "workspaceRoot": workspace, "originalWorkspaceRoot": workspace
            },
            "messages": [{"role": "user", "content": "p"}]
        });
        ubume_json::from_str(&text.to_string()).expect("a record")
    });
    let busy_lease = scenario.busy.then(|| {
        acquire_ownership(&app.services.host, &workspace, "execution", &time).expect("held")
    });
    let steps = scenario.steps.clone();
    let cancel_first = scenario.cancel_before_start;
    let (setup_log, clock) = (Arc::clone(&log), time.clone());
    let setup_workspace = workspace.clone();
    run_app(&mut app, move |app, cx| {
        app.state.active_conversation = record;
        app.hooks.plan_flow.run.finalizer = Some(finalizer());
        let tap_log = Arc::clone(&setup_log);
        app.hooks.plan_flow.run.tap = Some(Rc::new(move |now, action, detail| {
            tap_log
                .lock()
                .expect("log")
                .push((now - start, action.to_string(), detail));
        }));
        let timing = create_prompt_run_timing(&*app.services.clock);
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
                backend_label: "Noting".to_string(),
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
        let provider: Arc<dyn BackendProvider> = Arc::new(Noting {
            log: Arc::clone(&setup_log),
            clock: clock.clone(),
            start,
        });
        let route_of_run = route.clone();
        start_provider_run_session(
            app,
            cx,
            ProviderRunPlan {
                run_id: RUN_ID,
                turn_id: TURN_ID,
                route: route.clone(),
                lifecycle: PromptRunLifecycle::default(),
                submit_timing: timing,
                safe_display_prompt: "prompt".to_string(),
                safe_provider_prompt: "edit the files please".to_string(),
                runtime_for_turn: runtime,
                fast_cleanup_run: false,
                effective_mode: Mode::FullAuto,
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
        if cancel_first {
            // The cancel of the reference's script: the run is detached, then cleaned up.
            setup_log
                .lock()
                .expect("log")
                .push((0.0, "cancel".into(), Value::Null));
            app.state.active_run_id = None;
            if let Some(cleanup) = app.state.cleanup.take() {
                cleanup(app, cx);
            }
            // The stand-in finalizer leaves the screen busy, whose clock would tick forever.
            cx.set_timeout(Duration::from_secs(5), |_, cx| cx.exit(0));
            return;
        }
        // The steps come at their own times; the provider has started by then because time
        // does not pass while work on other threads is under way.
        let dir = std::path::PathBuf::from(&setup_workspace);
        let last = steps.iter().map(|step| step.t).fold(0.0, f64::max);
        cx.set_timeout(Duration::from_secs_f64(last / 1000.0 + 5.0), |_, cx| {
            cx.exit(0)
        });
        for step in steps {
            let (route, dir, log, workspace) = (
                route_of_run.clone(),
                dir.clone(),
                Arc::clone(&setup_log),
                setup_workspace.clone(),
            );
            cx.set_timeout(Duration::from_secs_f64(step.t / 1000.0), move |app, cx| {
                match step.kind.as_str() {
                    "write" => {
                        let target = dir.join(step.path.as_deref().expect("a path"));
                        std::fs::create_dir_all(target.parent().expect("a folder")).expect("dir");
                        std::fs::write(target, step.text.as_deref().expect("text"))
                            .expect("written");
                    }
                    "remove" => {
                        std::fs::remove_file(dir.join(step.path.as_deref().expect("a path")))
                            .expect("removed");
                    }
                    _ => {
                        let name = step.name.as_deref().expect("a name");
                        let args = step.args.clone().unwrap_or_default();
                        handle_event(app, cx, RUN_ID, &route, event_of(name, &args));
                        let mut state = state_of(app, &workspace);
                        if name == "onResponse" {
                            // The reference ends a response in the same turn; here the last
                            // poll of the workspace is waited for, so its counts come later.
                            state["chars"] = Value::Null;
                            state["rollover"] = Value::Null;
                        }
                        log.lock()
                            .expect("log")
                            .push((step.t, "state".to_string(), state));
                    }
                }
            });
        }
    });

    let name = &scenario.name;
    let all: Vec<_> = log.lock().expect("log").clone();
    // The state after each report is compared on its own: how the reports and their effects
    // interleave at one instant is not something a user can see.
    let got_states: Vec<_> = all
        .iter()
        .filter(|item| item.1 == "state")
        .cloned()
        .collect();
    let got: Vec<_> = all
        .iter()
        .filter(|item| item.1 != "state")
        .map(|(t, action, detail)| {
            let text = generic(&ubume_json::to_string(detail).expect("text"), &workspace);
            (
                *t,
                action.clone(),
                ubume_json::from_str(&text).expect("value"),
            )
        })
        .collect();
    let want_states: Vec<&GoldenAction> = scenario
        .actions
        .iter()
        .filter(|action| action.action == "state")
        .collect();
    report.check(
        || format!("{name}: state count"),
        got_states.len(),
        want_states.len(),
    );
    for (number, (got, want)) in got_states.iter().zip(&want_states).enumerate() {
        report.check(|| format!("{name}: state {number} time"), got.0, want.t);
        let mut wanted = golden_state(&want.detail);
        if got.2["chars"].is_null() {
            wanted["chars"] = Value::Null;
            wanted["rollover"] = Value::Null;
        }
        report.check(
            || format!("{name}: state {number} detail"),
            canon(&got.2),
            canon(&wanted),
        );
    }
    let want: Vec<&GoldenAction> = scenario
        .actions
        .iter()
        .filter(|action| COMPARED.contains(&action.action.as_str()))
        .collect();
    report.check(|| format!("{name}: action count"), got.len(), want.len());
    for (number, (got, want)) in got.iter().zip(&want).enumerate() {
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
    // The notices the run wrote, against the reference's append-event records.
    let session = app.session.latest();
    let notices: Vec<(String, String, String)> = session
        .static_events
        .iter()
        .chain(&session.active_events)
        .filter_map(|event| match event {
            TimelineEvent::System(notice) => Some((
                "system".to_string(),
                notice.title.clone(),
                generic(&notice.content, &workspace),
            )),
            TimelineEvent::Error(notice) => Some((
                "error".to_string(),
                notice.title.clone(),
                generic(&notice.content, &workspace),
            )),
            _ => None,
        })
        .collect();
    let wanted_notices: Vec<(String, String, String)> = scenario
        .actions
        .iter()
        .filter(|action| action.action == "append-event")
        .map(|action| {
            let field = |key: &str| action.detail[key].as_str().unwrap_or_default().to_string();
            (field("type"), field("title"), field("content"))
        })
        .collect();
    report.check(|| format!("{name}: notices"), notices, wanted_notices);
    let checkpoints = normalized(&app.state.checkpoints, &workspace);
    report.check(
        || format!("{name}: checkpoints"),
        canon(&checkpoints),
        canon(&scenario.checkpoints),
    );
    let active = app
        .state
        .active_checkpoint
        .as_ref()
        .map_or(Value::Null, |active| {
            normalized(&active.checkpoint, &workspace)
        });
    report.check(
        || format!("{name}: active checkpoint"),
        canon(&active),
        canon(&scenario.active_checkpoint),
    );
    let restored = match &app.state.restored_file_boundary {
        None => json!("unset"),
        Some(boundary) => normalized(boundary, &workspace),
    };
    let wanted_restored = if scenario.restored_file_boundary == Value::Null {
        json!("unset")
    } else {
        scenario.restored_file_boundary.clone()
    };
    report.check(
        || format!("{name}: restored boundary"),
        restored,
        wanted_restored,
    );
    report.check(
        || format!("{name}: lease held at the end"),
        app.state.workspace_lease.is_some(),
        scenario.lease_held,
    );
    drop(busy_lease);
}

#[test]
fn the_workspace_side_of_runs_matches_the_reference() {
    let golden: Golden = load_golden("cli", "gaps_run_workspace.json");
    let mut report = Report::default();
    for scenario in &golden.scenarios {
        replay(scenario, &mut report);
    }
    report.finish("gaps_run_workspace");
}
