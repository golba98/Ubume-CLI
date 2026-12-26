//! Replays the session traces dumped from the reference by
//! `parity/core/session_reducers_session.ts`: tens of thousands of actions through
//! [`reduce_session_state`], each followed by a digest of the whole session state that must
//! equal the reference's. The script's header describes how actions are encoded.

#[path = "session_reducers_support.rs"]
mod support;

use std::collections::HashMap;

use support::{
    TickingClock, canonical, digest, golden, int, json, opt_f64, opt_str, run_params, string,
    typed, ui_action,
};
use ubume_core::Clock;
use ubume_core::config::runtime_types::ResolvedRuntimeConfig;
use ubume_core::providers::types::BackendProgressUpdate;
use ubume_core::session::app_session::{
    FinalizeRun, RunOutcome, SessionAction, SessionState, ShellStream, reduce_session_state,
};
use ubume_core::session::chat_lifecycle::create_run_event;
use ubume_core::session::live_render_scheduler::LiveRenderUpdate;
use ubume_core::session::types::{
    AssistantEvent, ExternalCliStatus, ResponsePresentation, RunProgressSource, TimelineEvent,
};
use ubume_json::Value;
use ubume_testkit::Report;

/// What the decoder keeps between actions of one trace.
struct Decoder<'a> {
    runtimes: &'a [ResolvedRuntimeConfig],
    clock: &'a TickingClock,
    /// The last progress text sent for each id.
    sent: HashMap<String, String>,
}

impl Decoder<'_> {
    fn events(&self, value: &Value) -> Vec<TimelineEvent> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                if item["type"] == "run-params" {
                    let runtime = &self.runtimes[int(item, "runtime") as usize];
                    TimelineEvent::Run(Box::new(create_run_event(
                        run_params(item, runtime),
                        self.clock,
                    )))
                } else {
                    typed(item)
                }
            })
            .collect()
    }

    fn slice(events: &[TimelineEvent], range: &Value) -> Vec<TimelineEvent> {
        let start = range[0].as_u64().unwrap() as usize;
        let end = range[1].as_u64().unwrap() as usize;
        events[start..end].to_vec()
    }

    fn progress(&mut self, value: &Value) -> BackendProgressUpdate {
        let id = string(value, "id");
        let encoded = &value["text"];
        let text = match encoded {
            Value::String(text) => text.clone(),
            _ if encoded.get("same").is_some() => self.sent[&id].clone(),
            _ => format!("{}{}", self.sent[&id], encoded["append"].as_str().unwrap()),
        };
        self.sent.insert(id.clone(), text.clone());
        BackendProgressUpdate {
            id,
            source: RunProgressSource::from_id(value["source"].as_str().unwrap()).unwrap(),
            text,
        }
    }

    fn live_update(&mut self, value: &Value) -> LiveRenderUpdate {
        match value["type"].as_str().unwrap() {
            "progress" => LiveRenderUpdate::Progress {
                update: self.progress(&value["update"]),
            },
            _ => typed(value),
        }
    }

    fn action<'c>(&mut self, state: &SessionState, value: &Value) -> SessionAction<'c>
    where
        Self: 'c,
    {
        let clock = self.clock;
        let run_id = || int(value, "runId");
        let turn_id = || int(value, "turnId");
        match value["type"].as_str().unwrap() {
            "APPEND_STATIC_EVENT" => SessionAction::AppendStaticEvent(
                self.events(&Value::Array(vec![value["event"].clone()]))
                    .remove(0),
            ),
            "APPEND_STATIC_EVENTS" => {
                SessionAction::AppendStaticEvents(self.events(&value["events"]))
            }
            "SET_INPUT" => SessionAction::SetInput {
                value: string(value, "value"),
                cursor: opt_f64(value, "cursor").map(|cursor| cursor as i64),
            },
            "RESET_INPUT" => SessionAction::ResetInput,
            "RESTORE_SESSION" => SessionAction::RestoreSession {
                events: Self::slice(&state.static_events, &value["fromStatic"]),
                value: string(value, "value"),
                cursor: int(value, "cursor") as usize,
                history: typed(&value["history"]),
                ui_state: value.get("uiState").map(typed),
            },
            "PUSH_HISTORY" => SessionAction::PushHistory {
                value: string(value, "value"),
            },
            "SUBMIT_PROMPT_RUN" => SessionAction::SubmitPromptRun {
                history_value: opt_str(value, "historyValue"),
                preserve_input: value
                    .get("preserveInput")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                events: self.events(&value["events"]),
                turn_id: turn_id(),
                run_id: run_id(),
            },
            "HISTORY_UP" => SessionAction::HistoryUp,
            "HISTORY_DOWN" => SessionAction::HistoryDown,
            "CLEAR_TRANSCRIPT" => SessionAction::ClearTranscript {
                seed_events: value.get("seedEvents").map(|events| self.events(events)),
            },
            "SET_ACTIVE_EVENTS" => SessionAction::SetActiveEvents {
                events: match value.get("fromActive") {
                    Some(range) => Self::slice(&state.active_events, range),
                    None => self.events(&value["events"]),
                },
            },
            "RUN_APPEND_ACTIVITY" => SessionAction::RunAppendActivity {
                run_id: run_id(),
                activity: typed(&value["activity"]),
            },
            "RUN_APPLY_PROGRESS_UPDATES" => SessionAction::RunApplyProgressUpdates {
                run_id: run_id(),
                updates: value["updates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|update| self.progress(update))
                    .collect(),
            },
            "RUN_UPSERT_TOOL_ACTIVITY" => SessionAction::RunUpsertToolActivity {
                run_id: run_id(),
                activity: typed(&value["activity"]),
            },
            "RUN_APPEND_PLAN_DELTA" => SessionAction::RunAppendPlanDelta {
                turn_id: turn_id(),
                run_id: run_id(),
                chunk: string(value, "chunk"),
            },
            "RUN_APPEND_ASSISTANT_DELTA" => {
                let factory = value["factory"].clone();
                SessionAction::RunAppendAssistantDelta {
                    turn_id: turn_id(),
                    run_id: run_id(),
                    chunk: string(value, "chunk"),
                    event_factory: Box::new(move || AssistantEvent {
                        id: int(&factory, "id"),
                        created_at: clock.now_ms(),
                        content: string(&factory, "content"),
                        content_chunks: typed(&factory["contentChunks"]),
                        turn_id: int(&factory, "turnId"),
                    }),
                }
            }
            "RUN_MARK_FINAL_ANSWER_OBSERVED" => SessionAction::RunMarkFinalAnswerObserved {
                run_id: run_id(),
                turn_id: turn_id(),
                response: opt_str(value, "response"),
            },
            "RUN_APPLY_LIVE_UPDATES" => {
                let factory = value["factory"].clone();
                SessionAction::RunApplyLiveUpdates {
                    turn_id: turn_id(),
                    run_id: run_id(),
                    updates: value["updates"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|update| self.live_update(update))
                        .collect(),
                    assistant_event_factory: Box::new(move |chunk: &str| AssistantEvent {
                        id: int(&factory, "id"),
                        created_at: clock.now_ms(),
                        content: String::new(),
                        content_chunks: vec![chunk.to_string()],
                        turn_id: int(&factory, "turnId"),
                    }),
                }
            }
            "FINALIZE_RUN" => {
                let factory = value["factory"].clone();
                SessionAction::FinalizeRun(FinalizeRun {
                    run_id: run_id(),
                    turn_id: turn_id(),
                    status: RunOutcome::from_id(value["status"].as_str().unwrap()).unwrap(),
                    message: opt_str(value, "message"),
                    response: opt_str(value, "response"),
                    duration_ms: opt_f64(value, "durationMs"),
                    response_presentation: opt_str(value, "responsePresentation")
                        .map(|id| ResponsePresentation::from_id(&id).unwrap()),
                    question: opt_str(value, "question"),
                    assistant_factory: Box::new(move || AssistantEvent {
                        id: int(&factory, "id"),
                        created_at: clock.now_ms(),
                        content: string(&factory, "content"),
                        content_chunks: Vec::new(),
                        turn_id: int(&factory, "turnId"),
                    }),
                })
            }
            "FINALIZE_SHELL" => SessionAction::FinalizeShell {
                shell_id: int(value, "shellId"),
                final_event: typed(&value["finalEvent"]),
            },
            "UPDATE_SHELL_LINES" => SessionAction::UpdateShellLines {
                shell_id: int(value, "shellId"),
                stream: ShellStream::from_id(value["stream"].as_str().unwrap()).unwrap(),
                lines: typed(&value["lines"]),
                earlier: 0,
            },
            "REMOVE_ACTIVE_RUNTIME" => SessionAction::RemoveActiveRuntime {
                run_id: run_id(),
                turn_id: value
                    .get("turnId")
                    .and_then(Value::as_f64)
                    .map(|turn| turn as i64),
            },
            "UI_ACTION" => SessionAction::UiAction(ui_action(&value["action"])),
            "SET_EXTERNAL_CLI_STATUS" => SessionAction::SetExternalCliStatus(
                ExternalCliStatus::from_id(value["status"].as_str().unwrap()).unwrap(),
            ),
            other => panic!("unknown action {other}"),
        }
    }
}

fn replay(name: &str, report: &mut Report) {
    let golden = golden(name);
    let clock = TickingClock::new(golden["tick"].as_f64().unwrap());
    let runtimes: Vec<ResolvedRuntimeConfig> = typed(&golden["runtimes"]);
    for (trace_index, trace) in golden["traces"].as_array().unwrap().iter().enumerate() {
        let mut decoder = Decoder {
            runtimes: &runtimes,
            clock: &clock,
            sent: HashMap::new(),
        };
        let mut state = SessionState::new(typed(&trace["initial"]));
        let mut diverged = false;
        for (step_index, step) in trace["steps"].as_array().unwrap().iter().enumerate() {
            clock.set(step["n"].as_f64().unwrap());
            let action = decoder.action(&state, &step["a"]);
            state = reduce_session_state(state, action, &clock);
            let got = digest(&json(&state));
            let want = step["h"].as_str().unwrap();
            if !diverged {
                report.check(
                    || {
                        format!(
                            "{name} trace {trace_index} step {step_index} after {}\nstate: {}",
                            step["a"],
                            canonical(&json(&state))
                        )
                    },
                    got.as_str(),
                    want,
                );
            }
            // After the first difference every later state differs too; one report is enough.
            diverged |= got != want;
        }
        if let Some(last) = trace.get("final").filter(|value| !value.is_null()) {
            report.check(
                || format!("{name} trace {trace_index} final state"),
                canonical(&json(&state)),
                canonical(last),
            );
        }
    }
}

#[test]
fn session_traces_match_the_reference() {
    let mut report = Report::default();
    for part in 1..=3 {
        replay(
            &format!("session_reducers_session_{part}.json"),
            &mut report,
        );
    }
    assert!(report.checked() > 25_000, "{} checks", report.checked());
    report.finish("session traces");
}
