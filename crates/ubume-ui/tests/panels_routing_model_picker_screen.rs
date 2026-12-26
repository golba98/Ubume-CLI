//! Replays the model picker goldens dumped by `parity/ui/panels_routing_model_picker_screen.ts`:
//! every frame the reference's Ink drew, cell for cell, with the callbacks after every key,
//! and the props changes made while the picker is open.

mod panel_support;
mod panels_routing_support;

use panel_support::{Driven, InkInput, check_frame, theme};
use panels_routing_support::{ContextsJson, LayoutJson, picker_layout};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::models::codex_model_capabilities::CodexModelCapability;
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
use ubume_ui::panels::model_picker_screen::{
    DEFAULT_MODEL_PICKER_PROVIDER_LABEL, ModelPickerAction, ModelPickerProps, ModelPickerState,
    PickerLayout, view,
};

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PropsJson {
    models: Vec<CodexModelCapability>,
    current_model: String,
    current_reasoning: String,
    active_provider_label: Option<String>,
    is_loading: Option<bool>,
    empty_message: Option<String>,
    route_text_override: Option<String>,
    refresh: Option<bool>,
    refresh_message: Option<String>,
}

impl PropsJson {
    fn props(&self, focused: bool) -> ModelPickerProps<'_> {
        ModelPickerProps {
            models: &self.models,
            current_model: &self.current_model,
            current_reasoning: &self.current_reasoning,
            active_provider_label: self
                .active_provider_label
                .as_deref()
                .unwrap_or(DEFAULT_MODEL_PICKER_PROVIDER_LABEL),
            is_loading: self.is_loading.unwrap_or(false),
            empty_message: self.empty_message.as_deref(),
            route_text_override: self.route_text_override.as_deref(),
            refresh: self.refresh.unwrap_or(false),
            refresh_message: self.refresh_message.as_deref(),
            focused,
        }
    }
}

/// A frame: Ink's frame after a fresh layout, and the live frame when the live instance's
/// cached layout drew something else.
#[derive(Deserialize)]
struct Recorded {
    frame: String,
    live: Option<String>,
    calls: Vec<Value>,
}

/// New props given to the open picker, and whether its sync effect ran.
#[derive(Deserialize)]
struct Rerender {
    columns: usize,
    layout: LayoutJson,
    contexts: Option<ContextsJson>,
    props: PropsJson,
    sync: bool,
}

#[derive(Deserialize)]
struct StepFrame {
    rerender: Option<Rerender>,
    write: Option<String>,
    wait: f64,
    frame: String,
    live: Option<String>,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    theme: String,
    cols: usize,
    rows: usize,
    columns: usize,
    shell: bool,
    layout: LayoutJson,
    contexts: Option<ContextsJson>,
    props: PropsJson,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[derive(Clone)]
struct Picker {
    state: ModelPickerState,
    props: PropsJson,
    layout: PickerLayout,
}

impl Driven for Picker {
    fn key(
        &mut self,
        rendered: &Self,
        input: &str,
        key: &Key,
        focused: bool,
        focus: &mut bool,
        _now: f64,
    ) -> Vec<Value> {
        if key.tab {
            *focus = true;
        }
        let props = rendered.props.props(focused);
        self.state
            .input(&rendered.state, input, key, &props, &rendered.layout)
            .into_iter()
            .map(|action| match action {
                ModelPickerAction::Select { model, reasoning } => {
                    json!({ "select": [model, reasoning] })
                }
                ModelPickerAction::Refresh => json!("refresh"),
                ModelPickerAction::Cancel(reason) => json!({ "cancel": reason.id() }),
            })
            .collect()
    }

    fn after_draw(&mut self, focus: &mut bool, _now: f64) -> Vec<Value> {
        let props = self.props.props(*focus);
        self.state.sync_effects(&props, &self.layout);
        Vec::new()
    }
}

fn replay(file: &str, name: &str) {
    let golden: Golden = load_golden("ui", file);
    let mut report = Report::default();
    let mut live_differs = 0;
    for case in &golden.cases {
        live_differs += usize::from(case.initial.live.is_some());
        live_differs += case
            .frames
            .iter()
            .filter(|step| step.live.is_some())
            .count();
        let theme = theme(&case.theme);
        let what = |step: &str| {
            format!(
                "{} {} {}x{} shell={} {step}",
                case.name, case.theme, case.cols, case.rows, case.shell
            )
        };
        let layout = picker_layout(&case.layout, case.contexts.as_ref());
        let props = case.props.clone();
        let state = ModelPickerState::new(&props.props(true), &layout);
        let mut picker = Picker {
            state,
            props,
            layout,
        };
        let mut ink = InkInput::new();
        let mut columns = case.columns;
        report.check(
            || what("initial calls"),
            Vec::<Value>::new(),
            case.initial.calls.clone(),
        );
        check_frame(
            &mut report,
            || what("initial"),
            &view(
                &picker.props.props(ink.focused),
                &picker.state,
                theme,
                &picker.layout,
            ),
            columns,
            &case.initial.frame,
        );
        for (index, step) in case.frames.iter().enumerate() {
            let mut calls = Vec::new();
            if let Some(rerender) = &step.rerender {
                picker.props = rerender.props.clone();
                picker.layout = picker_layout(&rerender.layout, rerender.contexts.as_ref());
                columns = rerender.columns;
                let props = picker.props.props(ink.focused);
                if rerender.sync {
                    picker.state.sync(&props, &picker.layout);
                } else {
                    picker.state.sync_effects(&props, &picker.layout);
                }
            }
            calls.extend(ink.step(&mut picker, step.write.as_deref(), step.wait));
            report.check(
                || what(&format!("calls after step {index} {:?}", step.write)),
                calls,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &view(
                    &picker.props.props(ink.focused),
                    &picker.state,
                    theme,
                    &picker.layout,
                ),
                columns,
                &step.frame,
            );
        }
    }
    eprintln!("{name}: {live_differs} recorded frames differ in the live instance's cached layout");
    report.finish(name);
}

#[test]
fn model_picker_frames_match_the_reference() {
    replay(
        "panels_routing_model_picker_screen.json",
        "panels_routing_model_picker_screen",
    );
}

#[test]
fn model_picker_keys_match_the_reference() {
    replay(
        "panels_routing_model_picker_keys.json",
        "panels_routing_model_picker_keys",
    );
}
