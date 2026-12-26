//! Replays the settings form goldens dumped by `parity/ui/panels_generic_settings_panel.ts`:
//! every frame the reference's Ink drew, cell for cell, and the callbacks after every key.

mod panel_support;

use indexmap::IndexMap;
use panel_support::{Driven, InkInput, check_frame, theme};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_term::input::Key;
use ubume_testkit::{KeyCase, KeyStep, Report, Snapshots, load_golden, rerun_keys};
use ubume_ui::panels::settings_panel::{
    DEFAULT_SETTINGS_TITLE, SettingChoice, SettingRow, SettingsPanelAction, SettingsPanelProps,
    SettingsPanelState, setting_values_object, view,
};

#[derive(Deserialize, Clone)]
struct OptionJson {
    value: String,
    label: String,
}

#[derive(Deserialize, Clone)]
struct DefinitionJson {
    key: String,
    label: String,
    description: Option<String>,
    options: Vec<OptionJson>,
}

#[derive(Deserialize, Clone)]
struct PropsJson {
    title: Option<String>,
    settings: Vec<DefinitionJson>,
    values: IndexMap<String, String>,
}

/// The first frame: Ink's frame after a fresh layout, and the live frame when the live
/// instance's cached layout drew something else.
#[derive(Deserialize)]
struct Recorded {
    frame: String,
    live: Option<String>,
    calls: Vec<Value>,
}

/// One input step and what followed, recorded as [`Recorded`] is.
#[derive(Deserialize)]
struct StepFrame {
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
    props: PropsJson,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[derive(Clone)]
struct Panel {
    state: SettingsPanelState,
    title: String,
    settings: Vec<SettingRow>,
}

const RECORDING: &str = "ui/settings_panel";

/// What a recording opens the panel with: each row's key and option values, and the values it
/// starts from. Titles, labels and descriptions are only drawn.
fn recorded_props(props: &PropsJson) -> Value {
    let settings: Vec<Value> = props
        .settings
        .iter()
        .map(|definition| {
            let options: Vec<&str> = definition
                .options
                .iter()
                .map(|option| option.value.as_str())
                .collect();
            json!([definition.key, options])
        })
        .collect();
    json!({ "settings": settings, "values": props.values })
}

fn opened(props: &Value) -> Panel {
    let settings: Vec<(String, Vec<String>)> =
        serde_json::from_value(props["settings"].clone()).expect("settings");
    Panel::new(&PropsJson {
        title: None,
        settings: settings
            .into_iter()
            .map(|(key, options)| DefinitionJson {
                label: key.clone(),
                key,
                description: None,
                options: options
                    .into_iter()
                    .map(|value| OptionJson {
                        label: value.clone(),
                        value,
                    })
                    .collect(),
            })
            .collect(),
        values: serde_json::from_value(props["values"].clone()).expect("values"),
    })
}

impl Panel {
    fn recorded_state(&self, focused: bool) -> Value {
        let selected = usize::try_from(self.state.selected_index)
            .ok()
            .and_then(|index| self.settings.get(index));
        json!({
            "index": self.state.selected_index,
            "selected": selected.map(|setting| &setting.key),
            "draft": self.state.draft,
            "focused": focused,
        })
    }

    fn new(props: &PropsJson) -> Panel {
        let settings = props
            .settings
            .iter()
            .map(|definition| SettingRow {
                key: definition.key.clone(),
                label: definition.label.clone(),
                description: definition.description.clone(),
                options: definition
                    .options
                    .iter()
                    .map(|option| SettingChoice {
                        value: option.value.clone(),
                        label: option.label.clone(),
                    })
                    .collect(),
            })
            .collect();
        Panel {
            state: SettingsPanelState::new(&props.values),
            title: props
                .title
                .clone()
                .unwrap_or_else(|| DEFAULT_SETTINGS_TITLE.to_string()),
            settings,
        }
    }

    fn props(&self, focused: bool) -> SettingsPanelProps<'_> {
        SettingsPanelProps {
            title: &self.title,
            settings: &self.settings,
            focused,
        }
    }
}

impl Driven for Panel {
    fn key(
        &mut self,
        rendered: &Self,
        _input: &str,
        key: &Key,
        focused: bool,
        focus: &mut bool,
        _now: f64,
    ) -> Vec<Value> {
        if key.tab {
            *focus = true;
        }
        let props = rendered.props(focused);
        self.state
            .input(&rendered.state, key, &props)
            .into_iter()
            .map(|action| match action {
                SettingsPanelAction::Save(values) => json!({
                    "save": ubume_json::stringify(&Value::Object(setting_values_object(&values))),
                }),
                SettingsPanelAction::Cancel => json!("cancel"),
            })
            .collect()
    }
}

#[test]
fn settings_panel_frames_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_generic_settings_panel.json");
    let mut report = Report::default();
    let mut live_differs = 0;
    let mut recorded = Vec::new();
    for case in &golden.cases {
        live_differs += usize::from(case.initial.live.is_some());
        live_differs += case
            .frames
            .iter()
            .filter(|step| step.live.is_some())
            .count();
        let mut panel = Panel::new(&case.props);
        let theme = theme(&case.theme);
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        let mut ink = InkInput::new();
        report.check(
            || what("initial calls"),
            Vec::<Value>::new(),
            case.initial.calls.clone(),
        );
        let mut keys = KeyCase {
            case: case.name.clone(),
            props: recorded_props(&case.props),
            calls: Vec::new(),
            state: panel.recorded_state(ink.focused),
            steps: Vec::new(),
        };
        check_frame(
            &mut report,
            || what("initial"),
            &view(&panel.props(ink.focused), &panel.state, theme),
            case.columns,
            &case.initial.frame,
        );
        for (index, step) in case.frames.iter().enumerate() {
            let got = ink.step(&mut panel, step.write.as_deref(), step.wait);
            report.check(
                || what(&format!("calls after step {index} {:?}", step.write)),
                got.clone(),
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &view(&panel.props(ink.focused), &panel.state, theme),
                case.columns,
                &step.frame,
            );
            keys.steps.push(KeyStep {
                keys: step.write.clone(),
                wait: step.wait as u64,
                calls: got,
                state: panel.recorded_state(ink.focused),
            });
        }
        recorded.push(keys);
    }
    eprintln!("{live_differs} recorded frames differ in the live instance's cached layout");
    report.finish("panels_generic_settings_panel");

    let mut snapshots = Snapshots::new(RECORDING);
    snapshots.keys("keys", &recorded);
    snapshots.finish();
    rerun_keys(RECORDING, "keys", |case| {
        let mut panel = opened(&case.props);
        let mut ink = InkInput::new();
        case.rerun((Vec::new(), panel.recorded_state(ink.focused)), |step| {
            let calls = ink.step(&mut panel, step.keys.as_deref(), step.wait as f64);
            (calls, panel.recorded_state(ink.focused))
        })
    });
}
