//! Replays the mode and theme picker goldens dumped by `parity/ui/panels_generic_simple_pickers.ts`:
//! every frame the reference's Ink drew, cell for cell, and the callbacks after every key.
//!
//! The reasoning picker and the budget editor are Ubume's own: what their keys do is recorded
//! in `snapshots/ui/reasoning_picker` and typed again from that recording.

mod panel_support;

use panel_support::{Driven, InkInput, Recorded, StepFrame, check_frame, theme};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::models::codex_model_capabilities::{
    CodexModelCapability, ModelCapabilitySource, ReasoningEffortCapability,
};
use ubume_core::models::reasoning_control::KnownReasoning;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::types::ReasoningControl;
use ubume_layout::Element;
use ubume_term::input::Key;
use ubume_testkit::{KeyCase, KeyStep, Report, Snapshots, load_golden, rerun_keys};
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

impl PropsJson {
    /// The model the reasoning cases are about, as Codex would list it.
    fn model(&self) -> CodexModelCapability {
        CodexModelCapability {
            id: "m".into(),
            model: "m".into(),
            label: "M".into(),
            description: None,
            available: true,
            hidden: false,
            is_default: false,
            default_reasoning_level: self.default_reasoning.clone(),
            supported_reasoning_levels: Some(self.reasoning_levels.clone()),
            reasoning_level_count: None,
            reasoning_control: self.control.clone(),
            reasoning_preference: None,
            source: ModelCapabilitySource::Runtime,
            raw: ubume_json::Value::Null,
        }
    }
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
    props: Value,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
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
                known: KnownReasoning::from(Some(&props.model())),
                provider_id: ProviderId::Openai,
                picked: props.current_reasoning.as_deref().unwrap_or_default(),
                current_model: props.current_model.as_deref().unwrap_or_default(),
                source_label: props.source_label.as_deref().unwrap_or("From Codex"),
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

const RECORDING: &str = "ui/simple_pickers";

/// The picker a recording opens: a budget editor, or a list picker in that many rows.
fn opened(props: &Value) -> Panel {
    let picker = props["picker"].as_str().expect("picker");
    // A budget editor opened by itself has no picker inputs and no rows.
    if props.get("props").is_none() {
        let control = serde_json::from_value(props["control"].clone()).expect("control");
        return Panel::budget(control, props["value"].as_str().expect("value"));
    }
    let layout = PanelLayout {
        mode: LayoutMode::Regular,
        available_rows: props["rows"].as_u64().expect("rows") as usize,
        available_cols: 80,
    };
    let inputs: PropsJson = serde_json::from_value(props["props"].clone()).expect("props");
    Panel::mount(picker, &inputs, layout)
}

impl Panel {
    fn recorded_state(&self, focused: bool) -> Value {
        match self {
            Panel::List { spec, state, .. } => json!({
                "index": state.selected_index,
                "selected": spec.items.get(state.selected_index).map(|item| &item.value),
                "scroll": state.scroll_offset,
                "focused": focused,
            }),
            Panel::Budget { state, .. } => json!({
                "draft": state.draft,
                "typed": state.entry,
                "focused": focused,
            }),
        }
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
) -> Vec<KeyStep> {
    let mut ink = InkInput::new();
    let mut steps = Vec::new();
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
            got.clone(),
            step.calls.clone(),
        );
        check_frame(
            report,
            || what(&format!("frame after step {index} {:?}", step.write)),
            &panel.draw(ink.focused, theme_name),
            columns,
            &step.frame,
        );
        steps.push(KeyStep {
            keys: step.write.clone(),
            wait: step.wait as u64,
            calls: got,
            state: panel.recorded_state(ink.focused),
        });
    }
    steps
}

/// A recording of `panel` as it is opened, before anything is typed.
fn key_case(case: &str, props: Value, panel: &Panel) -> KeyCase {
    KeyCase {
        case: case.to_string(),
        props,
        calls: Vec::new(),
        state: panel.recorded_state(InkInput::new().focused),
        steps: Vec::new(),
    }
}

#[test]
fn simple_pickers_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_generic_simple_pickers.json");
    let mut report = Report::default();
    let mut recorded = Vec::new();
    for case in &golden.cases {
        let props: PropsJson = serde_json::from_value(case.props.clone()).expect("props");
        let layout = panel_layout(&case.panel_layout);
        let panel = Panel::mount(&case.picker, &props, layout);
        let recorded_props = json!({
            "picker": case.picker,
            "props": case.props,
            "rows": layout.available_rows,
        });
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        let mut keys = key_case(&case.name, recorded_props, &panel);
        keys.steps = replay(
            &mut report,
            &what,
            panel,
            &case.theme,
            case.columns,
            &case.initial,
            &case.frames,
        );
        recorded.push(keys);
    }
    report.finish("panels_generic_simple_pickers");

    let mut snapshots = Snapshots::new(RECORDING);
    snapshots.keys("keys", &recorded);
    snapshots.finish();
    type_again(RECORDING);
}

#[test]
fn the_keys_of_the_reasoning_picker_do_what_they_did() {
    type_again("ui/reasoning_picker");
}

fn type_again(recording: &str) {
    rerun_keys(recording, "keys", |case| {
        let mut panel = opened(&case.props);
        let mut ink = InkInput::new();
        case.rerun((Vec::new(), panel.recorded_state(ink.focused)), |step| {
            let calls = ink.step(&mut panel, step.keys.as_deref(), step.wait as f64);
            (calls, panel.recorded_state(ink.focused))
        })
    });
}
