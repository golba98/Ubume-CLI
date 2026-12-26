//! Replays `golden/cli/app_lifecycle_focus.json`: where the keys go on each screen, the
//! recovery from a stale input mode, `return_to_chat_mode`, `return_from_update_overlay` and
//! the records the input diagnostics channel gets for each.
//!
//! The diagnostics channel is process-wide, so this file holds one test.

mod app_support;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use app_support::{app, host, run_app};
use serde::Deserialize;
use ubume_cli::app::App;
use ubume_cli::app::lifecycle::use_focus_routing::{
    return_from_update_overlay, return_to_chat_mode,
};
use ubume_cli::app::state::app_state::InputMode;
use ubume_core::perf::{self, Channel};
use ubume_core::session::plan_flow::PlanFlowState;
use ubume_core::session::types::Screen;
use ubume_json::{Object, Value, json};
use ubume_testkit::{IsolatedEnv, Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    screen: String,
    plan_kind: String,
    mode: String,
    model_picker_open: bool,
    model_loading: bool,
    model_selection: bool,
    theme_timer: bool,
    call: Option<Value>,
}

#[derive(Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
struct Observation {
    screen: String,
    composer_instance_key: u64,
    mode: String,
    focus_target: String,
    previous_screen: String,
    theme_timer_cleared: bool,
    records: Vec<Object>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Observed {
    after_render: Observation,
    after_call: Option<Observation>,
}

#[derive(Deserialize)]
struct Golden {
    steps: Vec<Step>,
    observed: Vec<Observed>,
}

fn plan_flow(kind: &str) -> PlanFlowState {
    let fields = json!({
        "kind": kind,
        "originalPrompt": "do it",
        "executionMode": "auto-edit",
        "constraints": [],
        "planFilePath": null,
        "currentPlan": "plan",
        "pendingFeedback": null,
        "mode": "revise",
    });
    PlanFlowState::deserialize(fields).expect("a plan flow state")
}

fn mode_id(mode: InputMode) -> &'static str {
    match mode {
        InputMode::Chat => "chat/input",
        InputMode::ModelPicker => "model-picker",
    }
}

type Records = Arc<Mutex<Vec<Object>>>;

fn observe(app: &App, records: &Records) -> Observation {
    let taken = std::mem::take(&mut *records.lock().unwrap_or_else(PoisonError::into_inner));
    Observation {
        screen: app.state.screen.get().id().to_string(),
        composer_instance_key: *app.state.composer_instance_key.get(),
        mode: mode_id(app.state.intended_input_mode).to_string(),
        focus_target: app.state.intended_focus_target.id().to_string(),
        previous_screen: app.state.previous_screen.id().to_string(),
        theme_timer_cleared: app.state.theme_preview_timer.is_none(),
        records: taken,
    }
}

/// The records without the stdin object, which is `null`s here, and without a `focus_route`
/// for the screen the one before it was for: how many draws a step takes, and so how often
/// the reference repeats that record, is Ink's business.
fn comparable(mut observation: Observation, routed: &mut String) -> Observation {
    observation.records.retain(|record| {
        let screen = record["screen"].as_str().unwrap_or_default();
        let repeats = record["event"] == "focus_route" && routed == screen;
        if record["event"] == "focus_route" {
            *routed = screen.to_string();
        }
        !repeats
    });
    for record in &mut observation.records {
        record.shift_remove("stdin");
    }
    observation
}

#[test]
fn focus_routing_matches_the_reference() {
    let golden: Golden = load_golden("cli", "app_lifecycle_focus.json");
    let records: Records = Arc::default();
    let sink = Arc::clone(&records);
    perf::install(
        &[Channel::Input],
        Arc::new(move |_, event, fields| {
            // Loading the models and drawing the model picker are other parts', which the
            // reference's side leaves out.
            if event.starts_with("model_loading") || event.starts_with("model_picker_panel_") {
                return;
            }
            let mut record = Object::new();
            record.insert("event".into(), Value::from(event));
            record.extend(fields);
            sink.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(record);
        }),
    );

    let sandbox = IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let mut report = Report::default();
    let (mut got_route, mut want_route) = (String::new(), String::new());
    // Ending the loop stops the timers, so the state of the preview timer is read inside it.
    let timer_cleared = Rc::new(Cell::new(true));

    for (index, (step, want)) in golden.steps.iter().zip(&golden.observed).enumerate() {
        if index == 0 {
            run_app(&mut app, |_, _| {});
        } else {
            let screen = Screen::from_id(&step.screen).expect("a screen");
            let flow = plan_flow(&step.plan_kind);
            let mode = if step.mode == "chat/input" {
                InputMode::Chat
            } else {
                InputMode::ModelPicker
            };
            let (open, loading, selecting, timer) = (
                step.model_picker_open,
                step.model_loading,
                step.model_selection,
                step.theme_timer,
            );
            let cleared = Rc::clone(&timer_cleared);
            run_app(&mut app, move |app, cx| {
                cx.set_timeout(Duration::from_secs(1), move |app, cx| {
                    cleared.set(app.state.theme_preview_timer.is_none());
                    // The usage panel redraws every second for as long as it is open.
                    cx.exit(0);
                });
                app.state.intended_input_mode = mode;
                app.state.model_picker_open = open;
                app.state.model_capabilities_busy.set(loading);
                app.state.model_selection_in_flight = selecting;
                app.state.theme_preview_timer =
                    timer.then(|| cx.set_timeout(Duration::from_secs(3600), |_, _| {}));
                app.state.plan_flow.set(flow);
                app.state.screen.set(screen);
            });
        }
        let mut got = comparable(observe(&app, &records), &mut got_route);
        if index > 0 {
            got.theme_timer_cleared = timer_cleared.get();
        }
        let mut expected = comparable(
            Observation {
                records: want.after_render.records.clone(),
                screen: want.after_render.screen.clone(),
                mode: want.after_render.mode.clone(),
                focus_target: want.after_render.focus_target.clone(),
                previous_screen: want.after_render.previous_screen.clone(),
                ..Observation {
                    composer_instance_key: want.after_render.composer_instance_key,
                    theme_timer_cleared: want.after_render.theme_timer_cleared,
                    ..empty()
                }
            },
            &mut want_route,
        );
        // The hook of the reference leaves a timer set by the test alone when the screen
        // does not change; this port does the same, so the timer's state is compared too.
        expected.theme_timer_cleared = want.after_render.theme_timer_cleared;
        report.check(|| format!("step {index} after drawing"), got, expected);

        if let Some(call) = &step.call {
            let call = Rc::new(call.clone());
            let cleared = Rc::clone(&timer_cleared);
            let armed = !want.after_render.theme_timer_cleared;
            run_app(&mut app, move |app, cx| {
                // Ending the previous loop stopped the timer the step armed; arm it again.
                app.state.theme_preview_timer =
                    armed.then(|| cx.set_timeout(Duration::from_secs(3600), |_, _| {}));
                cx.set_timeout(Duration::from_secs(1), move |app, cx| {
                    cleared.set(app.state.theme_preview_timer.is_none());
                    // The usage panel redraws every second for as long as it is open.
                    cx.exit(0);
                });
                match call["fn"].as_str() {
                    Some("returnToChatMode") => {
                        return_to_chat_mode(app, call["reason"].as_str().unwrap_or("unknown"));
                    }
                    _ => return_from_update_overlay(app),
                }
                // The reference's side draws again after the call.
                app.redraw();
            });
            let mut got = comparable(observe(&app, &records), &mut got_route);
            got.theme_timer_cleared = timer_cleared.get();
            let want = want
                .after_call
                .as_ref()
                .expect("an observation after the call");
            let expected = Observation {
                screen: want.screen.clone(),
                composer_instance_key: want.composer_instance_key,
                mode: want.mode.clone(),
                focus_target: want.focus_target.clone(),
                previous_screen: want.previous_screen.clone(),
                theme_timer_cleared: want.theme_timer_cleared,
                records: want.records.clone(),
            };
            report.check(
                || format!("step {index} after {:?}", step.call),
                got,
                comparable(expected, &mut want_route),
            );
        }
    }
    perf::uninstall();
    report.finish("focus routing");
}

fn empty() -> Observation {
    Observation {
        screen: String::new(),
        composer_instance_key: 0,
        mode: String::new(),
        focus_target: String::new(),
        previous_screen: String::new(),
        theme_timer_cleared: true,
        records: Vec::new(),
    }
}
