//! Replays the mode, theme and reasoning picker goldens dumped by
//! `parity/ui/panels_generic_simple_pickers.ts`: every frame the reference's Ink drew, cell
//! for cell, and the callbacks after every key.

mod panel_support;

use panel_support::{Driven, InkInput, Recorded, StepFrame, check_frame, theme};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::models::codex_model_capabilities::ReasoningEffortCapability;
use ubume_core::provider_runtime::types::ReasoningControl;
use ubume_layout::Element;
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::{LayoutMode, PanelLayout};
use ubume_ui::panels::reasoning_budget_picker::{
    self, ReasoningBudgetPickerAction, ReasoningBudgetPickerProps, ReasoningBudgetPickerState,
};
use ubume_ui::panels::selection_panel::{self, SelectionPanelAction, SelectionPanelState};
use ubume_ui::panels::simple_pickers::{
    PickerSpec, ReasoningPicker, ReasoningPickerInputs, mode_picker, reasoning_picker, theme_picker,
};

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
struct PanelLayoutJson {
    mode: Mode,
    available_rows: usize,
    available_cols: usize,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Compact,
    Regular,
    Expanded,
}

fn panel_layout(json: &PanelLayoutJson) -> PanelLayout {
    PanelLayout {
        mode: match json.mode {
            Mode::Compact => LayoutMode::Compact,
            Mode::Regular => LayoutMode::Regular,
            Mode::Expanded => LayoutMode::Expanded,
        },
        available_rows: json.available_rows,
        available_cols: json.available_cols,
    }
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PropsJson {
    current_mode: Option<String>,
    plan_mode: Option<bool>,
    current_theme: Option<String>,
    control: Option<ReasoningControl>,
    current_reasoning: Option<String>,
    current_model: Option<String>,
    #[serde(default)]
    reasoning_levels: Vec<ReasoningEffortCapability>,
    default_reasoning: Option<String>,
    source_label: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    picker: String,
    name: String,
    theme: String,
    cols: usize,
    rows: usize,
    columns: usize,
    panel_layout: PanelLayoutJson,
    props: PropsJson,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct Direct {
    value: String,
    control: ReasoningControl,
    columns: usize,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
    direct: Vec<Direct>,
}

/// A mounted picker: a selection panel set up by a builder, or the budget editor.
#[derive(Clone)]
enum Panel {
    List {
        spec: PickerSpec,
        state: SelectionPanelState,
        layout: PanelLayout,
    },
    Budget {
        control: ReasoningControl,
        state: ReasoningBudgetPickerState,
    },
}

impl Panel {
    fn mount(picker: &str, props: &PropsJson, layout: PanelLayout) -> Panel {
        let spec = match picker {
            "mode" => mode_picker(
                props.current_mode.as_deref().unwrap_or_default(),
                props.plan_mode.unwrap_or(false),
            ),
            "theme" => theme_picker(props.current_theme.as_deref().unwrap_or_default()),
            _ => match reasoning_picker(&ReasoningPickerInputs {
                control: props.control.as_ref(),
                current_reasoning: props.current_reasoning.as_deref().unwrap_or_default(),
                current_model: props.current_model.as_deref().unwrap_or_default(),
                reasoning_levels: &props.reasoning_levels,
                default_reasoning: props.default_reasoning.as_deref(),
                source_label: props.source_label.as_deref(),
            }) {
                ReasoningPicker::Levels(spec) => spec,
                ReasoningPicker::Budget { control, value } => {
                    return Panel::budget(control, &value);
                }
            },
        };
        let state = spec.state();
        let mut panel = Panel::List {
            spec,
            state,
            layout,
        };
        panel.effects();
        panel
    }

    fn budget(control: ReasoningControl, value: &str) -> Panel {
        let state = ReasoningBudgetPickerState::new(&control, value);
        Panel::Budget { control, state }
    }

    fn effects(&mut self) {
        if let Panel::List {
            spec,
            state,
            layout,
        } = self
        {
            state.sync_effects(&spec.props(true), Some(layout));
        }
    }

    fn draw(&self, focused: bool, theme_name: &str) -> Element {
        match self {
            Panel::List {
                spec,
                state,
                layout,
            } => {
                selection_panel::view(&spec.props(focused), state, theme(theme_name), Some(layout))
            }
            Panel::Budget { control, state } => reasoning_budget_picker::view(
                &ReasoningBudgetPickerProps { control, focused },
                state,
            ),
        }
    }
}

impl Driven for Panel {
    fn key(
        &mut self,
        rendered: &Self,
        input: &str,
        key: &Key,
        focused: bool,
        focus: &mut bool,
        _now: f64,
    ) -> Vec<Value> {
        // Ink's focus manager: Tab and Shift+Tab move focus to the next focusable, and this
        // picker is the only one.
        if key.tab {
            *focus = true;
        }
        match (self, rendered) {
            (
                Panel::List { spec, state, .. },
                Panel::List {
                    state: drawn,
                    layout,
                    ..
                },
            ) => {
                let props = spec.props(focused);
                state
                    .input(drawn, input, key, &props, Some(layout))
                    .into_iter()
                    .filter_map(|action| match action {
                        SelectionPanelAction::Select(value) => {
                            Some(json!(format!("select:{value}")))
                        }
                        SelectionPanelAction::Highlight(value) => {
                            spec.previews.then(|| json!(format!("highlight:{value}")))
                        }
                        SelectionPanelAction::Cancel => Some(json!("cancel")),
                        SelectionPanelAction::Replay => Some(json!("replay")),
                    })
                    .collect()
            }
            (Panel::Budget { control, state }, Panel::Budget { state: drawn, .. }) => {
                let props = ReasoningBudgetPickerProps { control, focused };
                state
                    .input(drawn, input, key, &props)
                    .into_iter()
                    .map(|action| match action {
                        ReasoningBudgetPickerAction::Select(value) => {
                            json!(format!("select:{value}"))
                        }
                        ReasoningBudgetPickerAction::Cancel => json!("cancel"),
                    })
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    fn after_draw(&mut self, _focus: &mut bool, _now: f64) -> Vec<Value> {
        self.effects();
        Vec::new()
    }
}

fn replay(
    report: &mut Report,
    what: &dyn Fn(&str) -> String,
    mut panel: Panel,
    theme_name: &str,
    columns: usize,
    initial: &Recorded,
    frames: &[StepFrame],
) {
    let mut ink = InkInput::new();
    report.check(
        || what("initial calls"),
        Vec::<Value>::new(),
        initial.calls.clone(),
    );
    check_frame(
        report,
        || what("initial"),
        &panel.draw(ink.focused, theme_name),
        columns,
        &initial.frame,
    );
    for (index, step) in frames.iter().enumerate() {
        let got = ink.step(&mut panel, step.write.as_deref(), step.wait);
        report.check(
            || what(&format!("calls after step {index} {:?}", step.write)),
            got,
            step.calls.clone(),
        );
        check_frame(
            report,
            || what(&format!("frame after step {index} {:?}", step.write)),
            &panel.draw(ink.focused, theme_name),
            columns,
            &step.frame,
        );
    }
}

#[test]
fn simple_pickers_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_generic_simple_pickers.json");
    let mut report = Report::default();
    for case in &golden.cases {
        let panel = Panel::mount(&case.picker, &case.props, panel_layout(&case.panel_layout));
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        replay(
            &mut report,
            &what,
            panel,
            &case.theme,
            case.columns,
            &case.initial,
            &case.frames,
        );
    }
    for direct in &golden.direct {
        let panel = Panel::budget(direct.control.clone(), &direct.value);
        let what = |step: &str| format!("budget editor {:?} {step}", direct.value);
        // The editor draws without theme colors, so any theme serves.
        replay(
            &mut report,
            &what,
            panel,
            "dark",
            direct.columns,
            &direct.initial,
            &direct.frames,
        );
    }
    report.finish("panels_generic_simple_pickers");
}
