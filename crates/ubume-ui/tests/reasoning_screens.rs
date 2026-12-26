//! What a person sees when they pick a reasoning level: the model picker, the reasoning list
//! and the budget editor, for every kind of model, in `snapshots/ui/reasoning_screens`.

use ubume_core::models::codex_model_capabilities::{
    CodexModelCapability, ModelCapabilitySource, ReasoningEffortCapability,
};
use ubume_core::models::reasoning_control::KnownReasoning;
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::types::{ReasoningControl, ReasoningTransport};
use ubume_layout::{Element, render_to_string};
use ubume_term::input::Key;
use ubume_testkit::{Grid, Snapshots};
use ubume_ui::layout::create_layout_snapshot;
use ubume_ui::panels::model_picker_screen::{
    self, ModelPickerProps, ModelPickerState, PickerLayout,
};
use ubume_ui::panels::reasoning_budget_picker::{
    self, ReasoningBudgetPickerProps, ReasoningBudgetPickerState,
};
use ubume_ui::panels::selection_panel;
use ubume_ui::panels::simple_pickers::{ReasoningPicker, ReasoningPickerInputs, reasoning_picker};
use ubume_ui::theme::Theme;

fn model(id: &str, label: &str, control: Option<ReasoningControl>) -> CodexModelCapability {
    CodexModelCapability {
        id: id.into(),
        model: id.into(),
        label: label.into(),
        description: None,
        available: true,
        hidden: false,
        is_default: false,
        default_reasoning_level: None,
        supported_reasoning_levels: None,
        reasoning_level_count: None,
        reasoning_control: control,
        reasoning_preference: None,
        source: ModelCapabilitySource::Runtime,
        raw: ubume_json::Value::Null,
    }
}

fn levels(ids: &[&str], default: &str, transport: ReasoningTransport) -> Option<ReasoningControl> {
    Some(ReasoningControl::Levels {
        levels: ids
            .iter()
            .map(|id| ReasoningEffortCapability {
                id: (*id).into(),
                label: (*id).into(),
                description: None,
            })
            .collect(),
        r#default: default.into(),
        transport,
    })
}

/// One situation: the models of a provider, the one in use and what was picked for it.
struct Scene {
    name: &'static str,
    provider: ProviderId,
    label: &'static str,
    models: Vec<CodexModelCapability>,
    picked: &'static str,
    /// The terminals it is drawn in.
    sizes: &'static [(u16, u16)],
}

const WIDTHS: &[(u16, u16)] = &[(60, 24), (100, 24), (160, 24)];
const ONE: &[(u16, u16)] = &[(100, 24)];

fn scenes() -> Vec<Scene> {
    use ReasoningTransport::{Parameter, Variant};
    let three = ["low", "medium", "high"];
    let scene = |name, provider, label, models, picked, sizes| Scene {
        name,
        provider,
        label,
        models,
        picked,
        sizes,
    };
    vec![
        scene(
            "levels",
            ProviderId::Openai,
            "OpenAI",
            vec![
                model("gpt-a", "GPT A", levels(&three, "medium", Parameter)),
                model("gpt-b", "GPT B", levels(&three, "low", Parameter)),
            ],
            "",
            &[(60, 24), (100, 24), (160, 24), (40, 12)],
        ),
        scene(
            "default_unknown",
            ProviderId::Local,
            "LM Studio",
            vec![model(
                "local",
                "Local model",
                levels(&["off", "on"], "", Parameter),
            )],
            "on",
            ONE,
        ),
        scene(
            "variants",
            ProviderId::Google,
            "Google",
            // One id for each level, shown as one row.
            ["high", "low", "medium"]
                .map(|effort| {
                    model(
                        &format!("gemini-pro-{effort}"),
                        "Gemini Pro",
                        levels(&three, "high", Variant),
                    )
                })
                .to_vec(),
            "",
            ONE,
        ),
        scene(
            "fixed",
            ProviderId::Local,
            "LM Studio",
            vec![model(
                "thinker",
                "Thinker",
                Some(ReasoningControl::Fixed {
                    label: "Always thinks".into(),
                }),
            )],
            "",
            ONE,
        ),
        scene(
            "nothing_known",
            ProviderId::Mistral,
            "Mistral Vibe",
            vec![model("devstral", "Devstral", None)],
            "",
            WIDTHS,
        ),
        scene(
            "budget",
            ProviderId::Local,
            "LM Studio",
            vec![model(
                "budgeted",
                "Budgeted",
                Some(ReasoningControl::Budget {
                    min: 1024,
                    max: 32768,
                    r#default: 8192,
                    auto: true,
                    can_disable: true,
                }),
            )],
            "",
            WIDTHS,
        ),
    ]
}

fn draw(snapshots: &mut Snapshots, name: &str, element: &Element, cols: u16, rows: u16) {
    let drawn = render_to_string(element, usize::from(cols));
    snapshots.screen(name, &Grid::from_ansi(&drawn, cols, rows));
}

fn layout(cols: u16, rows: u16) -> PickerLayout {
    let viewport = create_layout_snapshot(Some(cols), Some(rows), None);
    PickerLayout {
        layout: Some(viewport.layout()),
        content_width: Some(viewport.content_width),
        ..PickerLayout::default()
    }
}

#[test]
fn the_pickers_look_as_recorded() {
    let theme = Theme::built_in("purple").expect("the purple theme");
    let mut snapshots = Snapshots::new("ui/reasoning_screens");
    for scene in scenes() {
        for &(cols, rows) in scene.sizes {
            let current = &scene.models[0].model;
            let props = ModelPickerProps {
                models: &scene.models,
                current_model: current,
                current_reasoning: scene.picked,
                provider_id: scene.provider,
                active_provider_label: scene.label,
                is_loading: false,
                empty_message: None,
                route_text_override: None,
                refresh: true,
                refresh_message: None,
                focused: true,
            };
            let layout = layout(cols, rows);
            let state = ModelPickerState::new(&props, &layout);
            draw(
                &mut snapshots,
                &format!("model_picker_{}_{cols}x{rows}", scene.name),
                &model_picker_screen::view(&props, &state, theme, &layout),
                cols,
                rows,
            );

            let known = KnownReasoning::from(scene.models.first());
            let reasoning = format!("reasoning_{}_{cols}x{rows}", scene.name);
            // A model without a choice opens no panel.
            if known.no_choice(scene.label, current, "").is_some() {
                continue;
            }
            let geometry = layout.geometry(38, 20);
            match reasoning_picker(&ReasoningPickerInputs {
                known,
                provider_id: scene.provider,
                picked: scene.picked,
                current_model: current,
                source_label: "From the provider",
            }) {
                ReasoningPicker::Levels(spec) => {
                    let element = selection_panel::view(
                        &spec.props(true),
                        &spec.state(),
                        theme,
                        Some(&geometry.panel_layout),
                    );
                    draw(&mut snapshots, &reasoning, &element, cols, rows);
                }
                ReasoningPicker::Budget { control, value } => {
                    let element = reasoning_budget_picker::view(
                        &ReasoningBudgetPickerProps {
                            control: &control,
                            focused: true,
                        },
                        &ReasoningBudgetPickerState::new(&control, &value),
                    );
                    draw(&mut snapshots, &reasoning, &element, cols, rows);
                }
            }
        }
    }
    snapshots.finish();
}

/// One state of the model picker and the terminals to draw it on.
type State<'a> = (
    &'a str,
    &'a [CodexModelCapability],
    &'a str,
    bool,
    Option<&'a str>,
    usize,
    &'a [(u16, u16)],
);

/// What the picker shows besides levels: loading, a long list scrolled away from the model in
/// use, wide names and a refresh.
#[test]
fn the_model_pickers_other_states_look_as_recorded() {
    let theme = Theme::built_in("purple").expect("the purple theme");
    let mut snapshots = Snapshots::new("ui/model_picker_states");
    let many: Vec<_> = (0..40)
        .map(|at| model(&format!("model-{at}"), &format!("Model {at}"), None))
        .collect();
    let wide = vec![
        model("wide", "模型一号 ・ 長い名前のモデル", None),
        model("emoji", "Rocket 🚀 family 👨‍👩‍👧 model", None),
        model("long", &"a very long name ".repeat(8), None),
    ];
    let none = Vec::new();
    // Name, models, the one in use, loading, the refresh message, rows up, terminals.
    let states: [State; 4] = [
        ("loading", &none, "", true, None, 0, &[(100, 30)]),
        (
            "long_list",
            &many,
            "model-30",
            false,
            None,
            25,
            &[(100, 30), (60, 20)],
        ),
        ("wide_names", &wide, "wide", false, None, 0, &[(100, 30)]),
        (
            "refresh_message",
            &wide,
            "emoji",
            false,
            Some("Refreshing the list of models..."),
            0,
            &[(100, 30)],
        ),
    ];
    for (name, models, current, is_loading, refresh_message, up, sizes) in states {
        for &(cols, rows) in sizes {
            let props = ModelPickerProps {
                models,
                current_model: current,
                current_reasoning: "",
                provider_id: ProviderId::Openai,
                active_provider_label: "OpenAI",
                is_loading,
                empty_message: None,
                route_text_override: None,
                refresh: true,
                refresh_message,
                focused: true,
            };
            let layout = layout(cols, rows);
            let mut state = ModelPickerState::new(&props, &layout);
            for _ in 0..up {
                let rendered = state.clone();
                state.input(&rendered, "k", &Key::default(), &props, &layout);
                state.sync_effects(&props, &layout);
            }
            draw(
                &mut snapshots,
                &format!("{name}_{cols}x{rows}"),
                &model_picker_screen::view(&props, &state, theme, &layout),
                cols,
                rows,
            );
        }
    }
    snapshots.finish();
}
