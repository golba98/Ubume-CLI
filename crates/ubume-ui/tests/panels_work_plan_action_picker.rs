//! Replays the plan review prompt goldens dumped by
//! `parity/ui/panels_work_plan_action_picker.ts`: every frame the reference's Ink drew, cell
//! for cell, and the callbacks after every key and timer.
//!
//! What the keys do is also recorded apart from the look, in `snapshots/ui/plan_action_picker`:
//! the highlighted choice and whether the prompt holds the focus.

mod panel_support;

use panel_support::{Driven, InkInput, Recorded, StepFrame, check_frame, theme};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_term::input::Key;
use ubume_testkit::{KeyCase, KeyStep, Report, Snapshots, load_golden, rerun_keys};
use ubume_ui::panels::plan_action_picker::{
    PlanActionPickerAction, PlanActionPickerProps, PlanActionPickerState, view,
};

#[derive(Deserialize)]
struct Case {
    name: String,
    theme: String,
    cols: usize,
    rows: usize,
    columns: usize,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct Unfocused {
    theme: String,
    cols: usize,
    columns: usize,
    frame: String,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
    unfocused: Vec<Unfocused>,
}

#[derive(Clone)]
struct Picker {
    state: PlanActionPickerState,
    cols: usize,
}

fn calls(actions: Vec<PlanActionPickerAction>, focus: &mut bool) -> Vec<Value> {
    let mut calls = Vec::new();
    for action in actions {
        match action {
            PlanActionPickerAction::Select(value) => {
                calls.push(json!(format!("select:{}", value.id())));
            }
            PlanActionPickerAction::Cancel => calls.push(json!("cancel")),
            PlanActionPickerAction::Focus(_) => *focus = true,
        }
    }
    calls
}

impl Driven for Picker {
    fn raw(&mut self, chunk: &str, now: f64) -> Vec<Value> {
        self.state.on_raw_chunk(chunk, now);
        Vec::new()
    }

    fn key(
        &mut self,
        rendered: &Self,
        input: &str,
        key: &Key,
        focused: bool,
        focus: &mut bool,
        now: f64,
    ) -> Vec<Value> {
        let props = PlanActionPickerProps {
            cols: self.cols,
            focused,
        };
        let actions = self.state.input(&rendered.state, input, key, &props, now);
        calls(actions, focus)
    }

    fn after_draw(&mut self, focus: &mut bool, _now: f64) -> Vec<Value> {
        let actions = self.state.focus_effect(*focus).into_iter().collect();
        calls(actions, focus)
    }

    fn deadline(&self) -> Option<f64> {
        self.state.next_deadline()
    }

    fn fire(&mut self, now: f64) -> Vec<Value> {
        let actions = self.state.poll(now);
        calls(actions, &mut true)
    }
}

/// What a person could notice changing.
fn state(picker: &Picker, ink: &InkInput) -> Value {
    json!({
        "selected": picker.state.selected_value().id(),
        "focused": ink.focused,
    })
}

#[test]
fn plan_action_picker_frames_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_work_plan_action_picker.json");
    let mut report = Report::default();
    let mut recorded = Vec::new();
    for case in &golden.cases {
        let mut picker = Picker {
            state: PlanActionPickerState::default(),
            cols: case.cols,
        };
        let theme = theme(&case.theme);
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        let mut ink = InkInput::new();
        let draw = |picker: &Picker, focused: bool| {
            view(
                &PlanActionPickerProps {
                    cols: picker.cols,
                    focused,
                },
                &picker.state,
                theme,
            )
        };
        report.check(
            || what("initial calls"),
            Vec::<Value>::new(),
            case.initial.calls.clone(),
        );
        check_frame(
            &mut report,
            || what("initial"),
            &draw(&picker, ink.focused),
            case.columns,
            &case.initial.frame,
        );
        let opened = state(&picker, &ink);
        let mut steps = Vec::new();
        for (index, step) in case.frames.iter().enumerate() {
            let got = ink.step(&mut picker, step.write.as_deref(), step.wait);
            report.check(
                || what(&format!("calls after step {index} {:?}", step.write)),
                got,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &draw(&picker, ink.focused),
                case.columns,
                &step.frame,
            );
            steps.push(KeyStep {
                keys: step.write.clone(),
                wait: step.wait as u64,
                calls: step.calls.clone(),
                state: state(&picker, &ink),
            });
        }
        recorded.push(KeyCase {
            case: what(""),
            props: json!({ "cols": case.cols }),
            calls: Vec::new(),
            state: opened,
            steps,
        });
    }
    for case in &golden.unfocused {
        let element = view(
            &PlanActionPickerProps {
                cols: case.cols,
                focused: false,
            },
            &PlanActionPickerState::default(),
            theme(&case.theme),
        );
        check_frame(
            &mut report,
            || format!("unfocused {} {}", case.theme, case.cols),
            &element,
            case.columns,
            &case.frame,
        );
    }
    report.finish("panels_work_plan_action_picker");
    let mut snapshots = Snapshots::new("ui/plan_action_picker");
    snapshots.keys("keys", &recorded);
    snapshots.finish();
    type_the_recording_again();
}

/// Needs no golden, and stays when the frames go.
fn type_the_recording_again() {
    rerun_keys("ui/plan_action_picker", "keys", |case| {
        let mut picker = Picker {
            state: PlanActionPickerState::default(),
            cols: case.props["cols"].as_u64().expect("columns") as usize,
        };
        let mut ink = InkInput::new();
        case.rerun((Vec::new(), state(&picker, &ink)), |step| {
            let calls = ink.step(&mut picker, step.keys.as_deref(), step.wait as f64);
            (calls, state(&picker, &ink))
        })
    });
}
