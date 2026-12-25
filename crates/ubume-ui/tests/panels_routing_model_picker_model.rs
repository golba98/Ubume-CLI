//! Replays the model picker goldens dumped by `parity/ui/panels_routing_model_picker_model.ts`:
//! every exported function of the pure model over a seeded pool of models, the draft reducer
//! as long state traces, and the responsive window swept over list lengths, selections and
//! row budgets.

use serde::Deserialize;
use serde_json::Value;
use ubume_core::models::codex_model_capabilities::{
    CodexModelCapability, ReasoningEffortCapability,
};
use ubume_testkit::{Report, load_golden};
use ubume_ui::panels::model_picker_model::{
    ModelPickerSelection, ModelPickerSelectionAction, ModelPickerWindow, ModelPickerWindowMode,
    ModelPickerWindowParams, PickerStep, calculate_model_picker_window,
    collapse_gemini_effort_variants, get_compact_model_name, get_initial_cursor, get_model_name,
    get_model_source_marker, get_reasoning_levels, get_variant_model_ids, get_variant_reasoning,
    init_model_picker_selection, is_model_identified_by, model_picker_selection_reducer,
    normalize_draft_reasoning, resolve_variant_model_id,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PerModel {
    variant_ids: Vec<String>,
    identified_by: Vec<(String, bool)>,
    name: String,
    compact_name: String,
    reasoning_levels: Vec<ReasoningEffortCapability>,
    variant_reasoning: Vec<(String, Option<String>)>,
    resolved: Vec<(String, String, String)>,
    normalized: Vec<(String, String)>,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Selection {
    cursor: usize,
    identity: Option<String>,
    reasoning: String,
    requested_reasoning: Option<String>,
}

impl From<&ModelPickerSelection> for Selection {
    fn from(state: &ModelPickerSelection) -> Selection {
        Selection {
            cursor: state.cursor,
            identity: state.identity.clone(),
            reasoning: state.reasoning.clone(),
            requested_reasoning: state.requested_reasoning.clone(),
        }
    }
}

impl From<&Selection> for ModelPickerSelection {
    fn from(state: &Selection) -> ModelPickerSelection {
        ModelPickerSelection {
            cursor: state.cursor,
            identity: state.identity.clone(),
            reasoning: state.reasoning.clone(),
            requested_reasoning: state.requested_reasoning.clone(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListCase {
    models: Vec<usize>,
    current: String,
    current_reasoning: String,
    initial_cursor: usize,
    source_markers: Vec<Option<String>>,
    collapsed: Vec<Value>,
    init: Selection,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", tag = "type")]
enum Action {
    #[serde(rename = "move")]
    Move { models: Vec<usize>, direction: i64 },
    #[serde(rename = "select")]
    Select { models: Vec<usize>, index: i64 },
    #[serde(rename = "stepReasoning")]
    StepReasoning { models: Vec<usize>, direction: i64 },
    #[serde(rename = "setReasoning")]
    SetReasoning { reasoning: String },
    #[serde(rename = "sync")]
    #[serde(rename_all = "camelCase")]
    Sync {
        models: Vec<usize>,
        current_model: String,
        current_reasoning: String,
        active_changed: bool,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TraceInit {
    models: Vec<usize>,
    current_model: String,
    current_reasoning: String,
    state: Selection,
}

#[derive(Deserialize)]
struct TraceStep {
    action: Action,
    state: Selection,
}

#[derive(Deserialize)]
struct Trace {
    init: TraceInit,
    steps: Vec<TraceStep>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelGolden {
    pool: Vec<CodexModelCapability>,
    per_model: Vec<PerModel>,
    lists: Vec<ListCase>,
    traces: Vec<Trace>,
}

fn resolve(pool: &[CodexModelCapability], indexes: &[usize]) -> Vec<CodexModelCapability> {
    indexes.iter().map(|index| pool[*index].clone()).collect()
}

fn step(direction: i64) -> PickerStep {
    if direction < 0 {
        PickerStep::Previous
    } else {
        PickerStep::Next
    }
}

/// A model as JSON with its fields in any order; `raw` is compared apart, as written text, so
/// its key order counts.
fn model_value(model: &Value) -> (Value, String) {
    let mut fields = model.clone();
    let raw = fields
        .as_object_mut()
        .and_then(|fields| fields.remove("raw"))
        .unwrap_or(Value::Null);
    (fields, ubume_json::stringify(&raw))
}

#[test]
fn model_picker_model_matches_the_reference() {
    let golden: ModelGolden = load_golden("ui", "panels_routing_model_picker_model.json");
    let pool = &golden.pool;
    let mut report = Report::default();

    for (index, (model, want)) in pool.iter().zip(&golden.per_model).enumerate() {
        let what = |name: &str| format!("pool[{index}] {:?} {name}", model.model);
        report.check(
            || what("variant ids"),
            get_variant_model_ids(model),
            want.variant_ids.clone(),
        );
        for (id, identified) in &want.identified_by {
            report.check(
                || what(&format!("identified by {id:?}")),
                is_model_identified_by(model, id),
                *identified,
            );
        }
        report.check(|| what("name"), get_model_name(model), want.name.clone());
        report.check(
            || what("compact name"),
            get_compact_model_name(model),
            want.compact_name.clone(),
        );
        report.check(
            || what("reasoning levels"),
            get_reasoning_levels(Some(model)).to_vec(),
            want.reasoning_levels.clone(),
        );
        for (id, reasoning) in &want.variant_reasoning {
            report.check(
                || what(&format!("variant reasoning {id:?}")),
                get_variant_reasoning(Some(model), id),
                reasoning.clone(),
            );
        }
        for (reasoning, current, resolved) in &want.resolved {
            report.check(
                || what(&format!("resolve {reasoning:?} {current:?}")),
                resolve_variant_model_id(model, reasoning, current),
                resolved.clone(),
            );
        }
        for (reasoning, normalized) in &want.normalized {
            report.check(
                || what(&format!("normalize {reasoning:?}")),
                normalize_draft_reasoning(Some(model), reasoning),
                normalized.clone(),
            );
        }
    }

    const LABELS: [&str; 5] = ["Claude", "OpenAI", "Google", "claude", "Antigravity"];
    for (index, case) in golden.lists.iter().enumerate() {
        let models = resolve(pool, &case.models);
        let what = |name: &str| format!("list {index} {:?} {name}", case.models);
        report.check(
            || what("initial cursor"),
            get_initial_cursor(&models, &case.current),
            case.initial_cursor,
        );
        for (label, marker) in LABELS.iter().zip(&case.source_markers) {
            report.check(
                || what(&format!("source marker {label}")),
                get_model_source_marker(&models, label),
                marker.clone(),
            );
        }
        let collapsed: Vec<(Value, String)> = collapse_gemini_effort_variants(&models)
            .iter()
            .map(|model| model_value(&serde_json::to_value(model).unwrap_or(Value::Null)))
            .collect();
        let want: Vec<(Value, String)> = case.collapsed.iter().map(model_value).collect();
        report.check(|| what("collapsed"), collapsed, want);
        report.check(
            || what("init"),
            Selection::from(&init_model_picker_selection(
                &models,
                &case.current,
                &case.current_reasoning,
            )),
            Selection::from(&ModelPickerSelection::from(&case.init)),
        );
    }

    for (index, trace) in golden.traces.iter().enumerate() {
        let init = &trace.init;
        let models = resolve(pool, &init.models);
        let mut state =
            init_model_picker_selection(&models, &init.current_model, &init.current_reasoning);
        report.check(
            || format!("trace {index} init"),
            Selection::from(&state),
            Selection::from(&ModelPickerSelection::from(&init.state)),
        );
        for (number, step_case) in trace.steps.iter().enumerate() {
            let next = match &step_case.action {
                Action::Move { models, direction } => {
                    let models = resolve(pool, models);
                    model_picker_selection_reducer(
                        &state,
                        ModelPickerSelectionAction::Move {
                            models: &models,
                            direction: step(*direction),
                        },
                    )
                }
                Action::Select { models, index } => {
                    let models = resolve(pool, models);
                    model_picker_selection_reducer(
                        &state,
                        ModelPickerSelectionAction::Select {
                            models: &models,
                            index: *index,
                        },
                    )
                }
                Action::StepReasoning { models, direction } => {
                    let models = resolve(pool, models);
                    model_picker_selection_reducer(
                        &state,
                        ModelPickerSelectionAction::StepReasoning {
                            models: &models,
                            direction: step(*direction),
                        },
                    )
                }
                Action::SetReasoning { reasoning } => model_picker_selection_reducer(
                    &state,
                    ModelPickerSelectionAction::SetReasoning { reasoning },
                ),
                Action::Sync {
                    models,
                    current_model,
                    current_reasoning,
                    active_changed,
                } => {
                    let models = resolve(pool, models);
                    model_picker_selection_reducer(
                        &state,
                        ModelPickerSelectionAction::Sync {
                            models: &models,
                            current_model,
                            current_reasoning,
                            active_changed: *active_changed,
                        },
                    )
                }
            };
            report.check(
                || format!("trace {index} step {number}"),
                Selection::from(&next),
                Selection::from(&ModelPickerSelection::from(&step_case.state)),
            );
            // Continue from the reference's state so one difference is reported once.
            state = ModelPickerSelection::from(&step_case.state);
        }
    }
    report.finish("panels_routing_model_picker_model");
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ranges {
    item_count: [i64; 2],
    selected_index: [i64; 2],
    available_rows: [i64; 2],
    scroll_offset: Vec<i64>,
    has_source_marker: Vec<bool>,
    allow_full: Vec<bool>,
    active_model_index: Vec<i64>,
}

#[derive(Deserialize, Clone, Copy, Debug)]
#[serde(rename_all = "camelCase")]
struct Params {
    item_count: usize,
    selected_index: i64,
    available_rows: i64,
    scroll_offset: i64,
    has_source_marker: bool,
    allow_full: bool,
    active_model_index: i64,
}

#[derive(Deserialize, Debug, PartialEq, Clone)]
#[serde(rename_all = "camelCase")]
struct WindowOut {
    start: usize,
    end: usize,
    capacity: usize,
    selected_index: usize,
    has_overflow: bool,
    hidden_above: usize,
    hidden_below: usize,
    mode: String,
    show_current_line: bool,
    show_route_text: bool,
    show_reasoning_text: bool,
    show_source_marker: bool,
}

impl From<ModelPickerWindow> for WindowOut {
    fn from(window: ModelPickerWindow) -> WindowOut {
        WindowOut {
            start: window.start,
            end: window.end,
            capacity: window.capacity,
            selected_index: window.selected_index,
            has_overflow: window.has_overflow,
            hidden_above: window.hidden_above,
            hidden_below: window.hidden_below,
            mode: window.mode.as_str().to_string(),
            show_current_line: window.show_current_line,
            show_route_text: window.show_route_text,
            show_reasoning_text: window.show_reasoning_text,
            show_source_marker: window.show_source_marker,
        }
    }
}

#[derive(Deserialize)]
struct WindowCase {
    params: Params,
    out: WindowOut,
}

#[derive(Deserialize)]
struct WindowGolden {
    ranges: Ranges,
    sweep: String,
    windows: Vec<WindowCase>,
}

fn encode(window: &ModelPickerWindow) -> String {
    let digit = |value: usize| char::from_digit(value as u32, 36).unwrap_or('?');
    let bit = |value: bool| if value { '1' } else { '0' };
    let mode = match window.mode {
        ModelPickerWindowMode::Full => 'f',
        ModelPickerWindowMode::Compact => 'c',
        ModelPickerWindowMode::Windowed => 'w',
    };
    [
        digit(window.start),
        digit(window.end),
        digit(window.capacity),
        digit(window.selected_index),
        bit(window.has_overflow),
        digit(window.hidden_above),
        digit(window.hidden_below),
        mode,
        bit(window.show_current_line),
        bit(window.show_route_text),
        bit(window.show_reasoning_text),
        bit(window.show_source_marker),
    ]
    .iter()
    .collect()
}

#[test]
fn model_picker_window_matches_the_reference() {
    let golden: WindowGolden = load_golden("ui", "panels_routing_model_picker_window.json");
    let ranges = &golden.ranges;
    let mut report = Report::default();
    let mut offset = 0;
    for item_count in ranges.item_count[0]..=ranges.item_count[1] {
        for selected_index in ranges.selected_index[0]..=ranges.selected_index[1] {
            for available_rows in ranges.available_rows[0]..=ranges.available_rows[1] {
                for &scroll_offset in &ranges.scroll_offset {
                    for &has_source_marker in &ranges.has_source_marker {
                        for &allow_full in &ranges.allow_full {
                            for &active_model_index in &ranges.active_model_index {
                                let params = ModelPickerWindowParams {
                                    item_count: item_count as usize,
                                    selected_index,
                                    available_rows,
                                    scroll_offset,
                                    has_source_marker,
                                    allow_full,
                                    active_model_index,
                                };
                                let got = encode(&calculate_model_picker_window(params));
                                let want = golden.sweep.get(offset..offset + 12).unwrap_or("");
                                offset += 12;
                                report.check(|| format!("{params:?}"), got.as_str(), want);
                            }
                        }
                    }
                }
            }
        }
    }
    report.check(|| "sweep length".to_string(), offset, golden.sweep.len());
    for case in &golden.windows {
        let params = case.params;
        let got = calculate_model_picker_window(ModelPickerWindowParams {
            item_count: params.item_count,
            selected_index: params.selected_index,
            available_rows: params.available_rows,
            scroll_offset: params.scroll_offset,
            has_source_marker: params.has_source_marker,
            allow_full: params.allow_full,
            active_model_index: params.active_model_index,
        });
        report.check(
            || format!("window {params:?}"),
            WindowOut::from(got),
            case.out.clone(),
        );
    }
    report.finish("panels_routing_model_picker_window");
}
