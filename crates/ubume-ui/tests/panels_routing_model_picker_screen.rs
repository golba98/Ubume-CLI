//! Types the model picker's key recordings again, in `snapshots/ui/model_picker_screen`: what
//! the picker asks the application to do after each key, and what is highlighted, drafted and
//! scrolled, also when its props change while it is open. What it looks like is in
//! `tests/reasoning_screens.rs`.

#[path = "panels_routing_support/keys.rs"]
// Only typing a recording again is used here.
#[allow(dead_code)]
mod keys;
mod panel_support;

use panel_support::Driven;
use serde_json::{Value, json};
use ubume_core::models::codex_model_capabilities::CodexModelCapability;
use ubume_core::models::reasoning_control::ReasoningTool;
use ubume_term::input::Key;
use ubume_testkit::{KeyCase, rerun_keys};
use ubume_ui::layout::{AppLayoutBudget, BottomChromeBudget, LayoutMode, PanelLayout};
use ubume_ui::panels::model_picker_screen::{
    DEFAULT_MODEL_PICKER_PROVIDER_LABEL, ModelPickerAction, ModelPickerProps, ModelPickerState,
    PickerLayout,
};

#[derive(Clone)]
struct PropsJson {
    models: Vec<CodexModelCapability>,
    current_model: String,
    current_reasoning: String,
    active_provider_label: Option<String>,
    refresh: bool,
}

impl PropsJson {
    fn props(&self, focused: bool) -> ModelPickerProps<'_> {
        let label = self
            .active_provider_label
            .as_deref()
            .unwrap_or(DEFAULT_MODEL_PICKER_PROVIDER_LABEL);
        ModelPickerProps {
            models: &self.models,
            current_model: &self.current_model,
            current_reasoning: &self.current_reasoning,
            tool: match label {
                "Claude" | "Anthropic" => ReasoningTool::ClaudeCode,
                "Google" => ReasoningTool::Antigravity,
                "OpenAI" => ReasoningTool::Codex,
                _ => ReasoningTool::LmStudio,
            },
            active_provider_label: label,
            is_loading: false,
            empty_message: None,
            route_text_override: None,
            refresh: self.refresh,
            refresh_message: None,
            focused,
        }
    }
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
    let value = json!({
        "at": selection.cursor,
        "of": state.models().len(),
        "model": state.models().get(selection.cursor).map(|model| &model.id),
        "reasoning": selection.reasoning,
        "scroll": state.scroll_offset,
    });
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
        refresh: value["refresh"].as_bool().unwrap_or(false),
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

#[test]
fn the_keys_of_a_picker_just_opened_do_what_they_did() {
    rerun_keys("ui/model_picker_screen/opening", "keys", type_again);
}

#[test]
fn the_keys_of_the_model_picker_do_what_they_did() {
    rerun_keys("ui/model_picker_screen", "keys", type_again);
}
