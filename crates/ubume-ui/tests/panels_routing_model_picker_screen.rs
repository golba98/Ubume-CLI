//! Replays the model picker goldens dumped by `parity/ui/panels_routing_model_picker_screen.ts`:
//! every frame the reference's Ink drew, cell for cell, with the callbacks after every key,
//! and the props changes made while the picker is open.
//!
//! What the keys do is also recorded apart from the frames, in `snapshots/ui/model_picker_screen`,
//! and typed again from that recording alone. The thinking-budget editor's keys, whose frames
//! `panels_generic_simple_pickers` replays, are recorded here too.

#[path = "panels_routing_support/keys.rs"]
mod keys;
mod panel_support;
mod panels_routing_support;

use panel_support::{Driven, InkInput, check_frame, theme};
use panels_routing_support::{ContextsJson, LayoutJson, picker_layout};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::models::codex_model_capabilities::CodexModelCapability;
use ubume_core::provider_runtime::types::ReasoningControl;
use ubume_term::input::Key;
use ubume_testkit::{KeyCase, Report, load_golden, rerun_keys};
use ubume_ui::layout::{AppLayoutBudget, BottomChromeBudget, LayoutMode, PanelLayout};
use ubume_ui::panels::model_picker_screen::{
    DEFAULT_MODEL_PICKER_PROVIDER_LABEL, ModelPickerAction, ModelPickerProps, ModelPickerState,
    PickerLayout, view,
};
use ubume_ui::panels::reasoning_budget_picker::{
    self, ReasoningBudgetPickerAction, ReasoningBudgetPickerProps, ReasoningBudgetPickerState,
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

// ─── What the keys do ────────────────────────────────────────────────────────

/// What a person could notice changing in the open picker.
fn picker_state(picker: &Picker) -> Value {
    let state = &picker.state;
    let selection = &state.selection;
    let mut value = json!({
        "at": selection.cursor,
        "of": state.models().len(),
        "model": state.models().get(selection.cursor).map(|model| &model.id),
        "reasoning": selection.reasoning,
        "scroll": state.scroll_offset,
    });
    if let Some(asked) = &selection.requested_reasoning {
        value["asked"] = json!(asked);
    }
    value
}

/// The model lists too long to write into every case, by name.
fn named_models(name: &str) -> Vec<CodexModelCapability> {
    let (kind, count) = name.rsplit_once('-').expect("a list name");
    let count: usize = count.parse().expect("a count");
    (0..count)
        .map(|index| {
            let mut model = json!({
                "id": format!("model-{index}"),
                "model": format!("model-{index}"),
                "label": format!("Model {index}"),
                "available": true,
                "hidden": false,
                "isDefault": false,
                "defaultReasoningLevel": "",
                "source": "fallback",
                "raw": null,
            });
            if kind == "many" {
                let levels: Vec<Value> = [
                    ("low", "Low"),
                    ("medium", "Medium"),
                    ("high", "High"),
                    ("xhigh", "XHigh"),
                ]
                .iter()
                .take(1 + index % 4)
                .map(|(id, label)| json!({ "id": id, "label": label }))
                .collect();
                model["available"] = json!(index % 7 != 3);
                model["defaultReasoningLevel"] = json!("medium");
                if index % 2 == 0 {
                    model["source"] = json!("runtime");
                }
                if index % 5 != 0 {
                    model["reasoningLevelCount"] = json!(levels.len());
                    model["supportedReasoningLevels"] = json!(levels);
                }
            }
            serde_json::from_value(model).expect("a model")
        })
        .collect()
}

/// Takes out what only the drawing uses: descriptions and empty fields.
fn strip(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|key, value| key != "description" && !value.is_null());
            map.values_mut().for_each(strip);
        }
        Value::Array(items) => items.iter_mut().for_each(strip),
        _ => {}
    }
}

fn stripped(models: &[CodexModelCapability]) -> Value {
    let mut value = serde_json::to_value(models).expect("models as JSON");
    strip(&mut value);
    value
}

/// The list's name when it is one of the long ones, and the list itself otherwise.
fn models_json(models: &[CodexModelCapability]) -> Value {
    let list = stripped(models);
    ["many", "plain"]
        .iter()
        .map(|kind| format!("{kind}-{}", models.len()))
        .find(|name| models.len() > 10 && stripped(&named_models(name)) == list)
        .map_or(list, Value::from)
}

fn models_from(value: &Value) -> Vec<CodexModelCapability> {
    if let Some(name) = value.as_str() {
        return named_models(name);
    }
    value
        .as_array()
        .expect("a list of models")
        .iter()
        .map(|model| {
            let mut model = model.clone();
            if model.get("raw").is_none() {
                model["raw"] = Value::Null;
            }
            serde_json::from_value(model).expect("a model")
        })
        .collect()
}

/// What of the props and the surroundings changes what a key does.
fn props_json(picker: &Picker) -> Value {
    let props = &picker.props;
    let geometry = picker.layout.geometry(38, 20);
    let mut value = json!({
        "models": models_json(&props.models),
        "current": [props.current_model, props.current_reasoning],
        "rows": geometry.panel_layout.available_rows,
    });
    if let Some(label) = &props.active_provider_label {
        value["provider"] = json!(label);
    }
    if props.refresh == Some(true) {
        value["refresh"] = json!(true);
    }
    if picker
        .layout
        .app_layout_budget
        .is_some_and(|budget| !budget.show_panel_column_headers)
    {
        value["headers"] = json!(false);
    }
    value
}

/// Surroundings that give the panel `rows` rows, with or without room for column headers.
fn layout_of(rows: usize, headers: bool) -> PickerLayout {
    let budget = AppLayoutBudget {
        mode: LayoutMode::Regular,
        rows: 0,
        cols: 0,
        header_rows: 0,
        header_gap_rows: 0,
        panel_stage_padding_y: 0,
        active_panel_rows: 0,
        active_panel_cols: 0,
        bottom_chrome_budget: BottomChromeBudget {
            runtime_metadata_rows: 0,
            composer_rows: 0,
            transient_status_rows: 0,
            bottom_padding_rows: 0,
            total_rows: 0,
        },
        composer_rows: 0,
        show_normal_logo: false,
        show_compact_header: false,
        place_metadata_beside_logo: false,
        place_metadata_below_logo: false,
        transcript_rows: 0,
        panel_rows: 0,
        show_panel_column_headers: headers,
    };
    PickerLayout {
        panel_layout: Some(PanelLayout {
            mode: LayoutMode::Regular,
            available_rows: rows,
            available_cols: 80,
        }),
        app_layout_budget: Some(budget),
        ..PickerLayout::default()
    }
}

fn picker_from(value: &Value) -> (PropsJson, PickerLayout) {
    let text = |value: &Value| value.as_str().expect("a text").to_string();
    let props = PropsJson {
        models: models_from(&value["models"]),
        current_model: text(&value["current"][0]),
        current_reasoning: text(&value["current"][1]),
        active_provider_label: value["provider"].as_str().map(str::to_string),
        is_loading: None,
        empty_message: None,
        route_text_override: None,
        refresh: value["refresh"].as_bool(),
        refresh_message: None,
    };
    let rows = value["rows"].as_u64().expect("rows") as usize;
    let layout = layout_of(rows, value["headers"].as_bool().unwrap_or(true));
    (props, layout)
}

fn apply(picker: &mut Picker, focused: bool, sync: bool) {
    let props = picker.props.props(focused);
    if sync {
        picker.state.sync(&props, &picker.layout);
    } else {
        picker.state.sync_effects(&props, &picker.layout);
    }
}

fn open(props: PropsJson, layout: PickerLayout) -> Picker {
    let state = ModelPickerState::new(&props.props(true), &layout);
    Picker {
        state,
        props,
        layout,
    }
}

fn type_again(case: &KeyCase) -> KeyCase {
    let (props, layout) = picker_from(&case.props);
    let changes = case.props["changes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    keys::rerun(
        case,
        open(props, layout),
        picker_state,
        |picker, ink, step| {
            for change in changes
                .iter()
                .filter(|change| change["step"] == json!(step))
            {
                (picker.props, picker.layout) = picker_from(change);
                apply(picker, ink.focused, change["sync"] == json!(true));
            }
        },
    )
}

fn replay(file: &str, name: &str, folder: &str) {
    let mut cases = Vec::new();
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
        let mut picker = open(props, layout);
        let mut recorded = KeyCase {
            case: what("").trim_end().to_string(),
            props: props_json(&picker),
            calls: Vec::new(),
            state: picker_state(&picker),
            steps: Vec::new(),
        };
        let mut changes = Vec::new();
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
                let mut change = props_json(&picker);
                change["step"] = json!(index);
                change["sync"] = json!(rerender.sync);
                changes.push(change);
                apply(&mut picker, ink.focused, rerender.sync);
            }
            calls.extend(ink.step(&mut picker, step.write.as_deref(), step.wait));
            recorded.steps.push(keys::step(
                step.write.as_deref(),
                step.wait,
                calls.clone(),
                picker_state(&picker),
            ));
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
        if !changes.is_empty() {
            recorded.props["changes"] = Value::Array(changes);
        }
        cases.push(recorded);
    }
    eprintln!("{name}: {live_differs} recorded frames differ in the live instance's cached layout");
    report.finish(name);
    keys::record(folder, &cases);
    rerun_keys(folder, "keys", type_again);
}

#[test]
fn model_picker_frames_match_the_reference() {
    replay(
        "panels_routing_model_picker_screen.json",
        "panels_routing_model_picker_screen",
        "ui/model_picker_screen/opening",
    );
}

#[test]
fn model_picker_keys_match_the_reference() {
    replay(
        "panels_routing_model_picker_keys.json",
        "panels_routing_model_picker_keys",
        "ui/model_picker_screen",
    );
}

// ─── Thinking-budget editor ──────────────────────────────────────────────────

/// The cases of the simple pickers' golden that open the editor on its own.
#[derive(Deserialize)]
struct BudgetGolden {
    direct: Vec<BudgetCase>,
}

#[derive(Deserialize)]
struct BudgetCase {
    control: ReasoningControl,
    value: String,
    initial: Recorded,
    frames: Vec<StepFrame>,
    columns: usize,
}

#[derive(Clone)]
struct Budget {
    control: ReasoningControl,
    state: ReasoningBudgetPickerState,
}

impl Budget {
    fn open(control: ReasoningControl, value: &str) -> Budget {
        let state = ReasoningBudgetPickerState::new(&control, value);
        Budget { control, state }
    }

    fn view(&self, focused: bool) -> ubume_layout::Element {
        let control = &self.control;
        reasoning_budget_picker::view(
            &ReasoningBudgetPickerProps { control, focused },
            &self.state,
        )
    }
}

impl Driven for Budget {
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
        let control = &self.control;
        self.state
            .input(
                &rendered.state,
                input,
                key,
                &ReasoningBudgetPickerProps { control, focused },
            )
            .into_iter()
            .map(|action| match action {
                ReasoningBudgetPickerAction::Select(value) => json!(format!("select:{value}")),
                ReasoningBudgetPickerAction::Cancel => json!("cancel"),
            })
            .collect()
    }
}

fn budget_state(budget: &Budget) -> Value {
    json!({ "draft": budget.state.draft, "typed": budget.state.entry })
}

#[test]
fn budget_editor_keys_match_the_reference() {
    let golden: BudgetGolden = load_golden("ui", "panels_generic_simple_pickers.json");
    let mut report = Report::default();
    let mut cases = Vec::new();
    for case in &golden.direct {
        let mut budget = Budget::open(case.control.clone(), &case.value);
        let what = |step: &str| format!("budget editor {:?} {step}", case.value);
        let mut recorded = KeyCase {
            case: what("").trim_end().to_string(),
            props: json!({ "control": case.control, "value": case.value }),
            calls: Vec::new(),
            state: budget_state(&budget),
            steps: Vec::new(),
        };
        let mut ink = InkInput::new();
        check_frame(
            &mut report,
            || what("initial"),
            &budget.view(ink.focused),
            case.columns,
            &case.initial.frame,
        );
        for (index, step) in case.frames.iter().enumerate() {
            let calls = ink.step(&mut budget, step.write.as_deref(), step.wait);
            recorded.steps.push(keys::step(
                step.write.as_deref(),
                step.wait,
                calls.clone(),
                budget_state(&budget),
            ));
            report.check(
                || what(&format!("calls after step {index} {:?}", step.write)),
                calls,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &budget.view(ink.focused),
                case.columns,
                &step.frame,
            );
        }
        cases.push(recorded);
    }
    report.finish("budget editor keys");
    keys::record("ui/reasoning_budget_picker", &cases);
    rerun_keys("ui/reasoning_budget_picker", "keys", |case| {
        let control = serde_json::from_value(case.props["control"].clone()).expect("a control");
        let value = case.props["value"].as_str().expect("a value");
        keys::rerun(
            case,
            Budget::open(control, value),
            budget_state,
            |_, _, _| {},
        )
    });
}
