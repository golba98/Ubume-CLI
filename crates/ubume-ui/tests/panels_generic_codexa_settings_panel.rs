//! Replays the Codexa Native settings goldens dumped by
//! `parity/ui/panels_generic_codexa_settings_panel.ts`: every frame the reference's Ink drew,
//! cell for cell, and the saved options after every key.

mod panel_support;

use panel_support::{Driven, InkInput, check_frame, theme};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_json::Object;
use ubume_layout::Element;
use ubume_term::input::Key;
use ubume_testkit::{KeyCase, KeyStep, Report, Snapshots, load_golden, rerun_keys};
use ubume_ui::panels::codexa_settings_panel::{
    CODEXA_SETTINGS_TITLE, CodexaSettingsForm, codexa_settings_form, invalid_view,
    save_codexa_settings,
};
use ubume_ui::panels::settings_panel::{
    SettingsPanelAction, SettingsPanelProps, SettingsPanelState, view,
};
use ubume_ui::theme::Theme;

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
    options: Option<Object>,
    absent: bool,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[derive(Clone)]
struct Panel {
    options: Option<Object>,
    form: Option<(CodexaSettingsForm, SettingsPanelState)>,
}

const RECORDING: &str = "ui/codexa_settings_panel";

impl Panel {
    fn recorded_state(&self, focused: bool) -> Value {
        // Invalid saved settings show an error line and no form.
        let Some((form, state)) = &self.form else {
            return json!({ "form": null, "focused": focused });
        };
        let selected = usize::try_from(state.selected_index)
            .ok()
            .and_then(|index| form.settings.get(index));
        json!({
            "index": state.selected_index,
            "selected": selected.map(|setting| &setting.key),
            "draft": state.draft,
            "focused": focused,
        })
    }

    fn new(options: Option<Object>) -> Panel {
        let form = codexa_settings_form(options.as_ref()).map(|form| {
            let state = SettingsPanelState::new(&form.values);
            (form, state)
        });
        Panel { options, form }
    }

    fn view(&self, focused: bool, theme: &Theme) -> Element {
        match &self.form {
            Some((form, state)) => view(
                &SettingsPanelProps {
                    title: CODEXA_SETTINGS_TITLE,
                    settings: &form.settings,
                    focused,
                },
                state,
                theme,
            ),
            None => invalid_view(),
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
        let (Some((form, state)), Some((_, drawn))) = (&mut self.form, &rendered.form) else {
            // The error line registers nothing to focus.
            return Vec::new();
        };
        if key.tab {
            *focus = true;
        }
        let props = SettingsPanelProps {
            title: CODEXA_SETTINGS_TITLE,
            settings: &form.settings,
            focused,
        };
        state
            .input(drawn, key, &props)
            .into_iter()
            .map(|action| match action {
                SettingsPanelAction::Save(draft) => {
                    match save_codexa_settings(self.options.as_ref(), &draft) {
                        Ok(saved) => {
                            json!({ "save": ubume_json::stringify(&Value::Object(saved)) })
                        }
                        Err(error) => json!({ "error": error }),
                    }
                }
                SettingsPanelAction::Cancel => json!("cancel"),
            })
            .collect()
    }
}

#[test]
fn codexa_settings_panel_frames_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_generic_codexa_settings_panel.json");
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
        let options = if case.absent {
            None
        } else {
            Some(case.options.clone().unwrap_or_default())
        };
        // Without `options` there are no saved settings at all.
        let props = match &options {
            Some(options) => json!({ "options": options }),
            None => json!({}),
        };
        let mut panel = Panel::new(options);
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
            props,
            calls: Vec::new(),
            state: panel.recorded_state(ink.focused),
            steps: Vec::new(),
        };
        check_frame(
            &mut report,
            || what("initial"),
            &panel.view(ink.focused, theme),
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
                &panel.view(ink.focused, theme),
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
    report.finish("panels_generic_codexa_settings_panel");

    let mut snapshots = Snapshots::new(RECORDING);
    snapshots.keys("keys", &recorded);
    snapshots.finish();
    rerun_keys(RECORDING, "keys", |case| {
        let options = case.props.get("options").map(|options| {
            options
                .as_object()
                .cloned()
                .expect("saved settings are a record")
        });
        let mut panel = Panel::new(options);
        let mut ink = InkInput::new();
        case.rerun((Vec::new(), panel.recorded_state(ink.focused)), |step| {
            let calls = ink.step(&mut panel, step.keys.as_deref(), step.wait as f64);
            (calls, panel.recorded_state(ink.focused))
        })
    });
}
