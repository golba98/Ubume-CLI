//! Replays the text prompt goldens dumped by `parity/ui/panels_generic_text_entry_panel.ts`:
//! every frame the reference's Ink drew, cell for cell, and the callbacks after every key.

mod panel_support;

use panel_support::{Driven, InkInput, check_frame, theme};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_term::input::Key;
use ubume_testkit::{KeyCase, KeyStep, Report, Snapshots, load_golden, rerun_keys};
use ubume_ui::panels::text_entry_panel::{
    DEFAULT_FOOTER_HINT, DEFAULT_INPUT_LABEL, TextEntryPanelAction, TextEntryPanelProps,
    TextEntryPanelState, measure_text_entry_panel_rows, view,
};

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PropsJson {
    title: String,
    subtitle: String,
    placeholder: Option<String>,
    initial_value: Option<String>,
    input_label: Option<String>,
    footer_hint: Option<String>,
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
#[serde(rename_all = "camelCase")]
struct Golden {
    measured_rows: usize,
    cases: Vec<Case>,
    surrogates: Vec<Case>,
}

#[derive(Clone)]
struct Panel {
    state: TextEntryPanelState,
    props: PropsJson,
}

impl Panel {
    fn props(&self, focused: bool) -> TextEntryPanelProps<'_> {
        TextEntryPanelProps {
            title: &self.props.title,
            subtitle: &self.props.subtitle,
            placeholder: self.props.placeholder.as_deref().unwrap_or(""),
            input_label: self
                .props
                .input_label
                .as_deref()
                .unwrap_or(DEFAULT_INPUT_LABEL),
            footer_hint: self
                .props
                .footer_hint
                .as_deref()
                .unwrap_or(DEFAULT_FOOTER_HINT),
            focused,
        }
    }
}

/// Code units as text, or as numbers where editing split a surrogate pair.
fn readable(units: &[u16]) -> Value {
    match String::from_utf16(units) {
        Ok(text) => json!(text),
        Err(_) => json!(units),
    }
}

impl Panel {
    /// Only the initial value matters to the keys; the rest of the props is drawn.
    fn opened(initial_value: &str) -> Panel {
        Panel {
            state: TextEntryPanelState::new(initial_value),
            props: PropsJson {
                title: String::new(),
                subtitle: String::new(),
                placeholder: None,
                initial_value: Some(initial_value.to_string()),
                input_label: None,
                footer_hint: None,
            },
        }
    }

    fn recorded_state(&self, focused: bool) -> Value {
        json!({
            "value": readable(self.state.value_units()),
            "cursor": self.state.cursor(),
            "focused": focused,
        })
    }
}

/// The calls as a recording holds them: a submitted value as text.
fn recorded_calls(calls: Vec<Value>) -> Vec<Value> {
    calls
        .into_iter()
        .map(|call| match call.get("submit") {
            Some(units) => {
                let units: Vec<u16> = serde_json::from_value(units.clone()).expect("code units");
                json!({ "submit": readable(&units) })
            }
            None => call,
        })
        .collect()
}

/// Records what `cases` did, then types it all again from the recording alone.
fn record(folder: &str, cases: &[KeyCase]) {
    let mut snapshots = Snapshots::new(folder);
    snapshots.keys("keys", cases);
    snapshots.finish();
    rerun_keys(folder, "keys", |case| {
        let initial_value = case.props["initialValue"].as_str().expect("initial value");
        let mut panel = Panel::opened(initial_value);
        let mut ink = InkInput::new();
        case.rerun((Vec::new(), panel.recorded_state(ink.focused)), |step| {
            let calls = ink.step(&mut panel, step.keys.as_deref(), step.wait as f64);
            (recorded_calls(calls), panel.recorded_state(ink.focused))
        })
    });
}

/// JavaScript's `trim()` on code units.
fn trimmed(units: &[u16]) -> Vec<u16> {
    let space =
        |unit: &u16| char::from_u32(u32::from(*unit)).is_some_and(ubume_text::js::is_whitespace);
    let start = units
        .iter()
        .position(|unit| !space(unit))
        .unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|unit| !space(unit))
        .map_or(start, |index| index + 1);
    units[start..end.max(start)].to_vec()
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
        if key.tab {
            *focus = true;
        }
        let props = rendered.props(focused);
        self.state
            .input(&rendered.state, input, key, &props)
            .into_iter()
            .map(|action| match action {
                TextEntryPanelAction::Submit(value) => {
                    let units = trimmed(rendered.state.value_units());
                    // The submitted string is the drawn value, trimmed.
                    assert_eq!(value, String::from_utf16_lossy(&units));
                    json!({ "submit": units })
                }
                TextEntryPanelAction::Cancel => json!("cancel"),
            })
            .collect()
    }
}

/// Replays `cases` and returns how many recorded frames the live instance drew differently
/// from a fresh layout, and what the keys did.
fn replay(report: &mut Report, cases: &[Case]) -> (usize, Vec<KeyCase>) {
    let mut live_differs = 0;
    let mut recorded = Vec::new();
    for case in cases {
        live_differs += usize::from(case.initial.live.is_some());
        live_differs += case
            .frames
            .iter()
            .filter(|step| step.live.is_some())
            .count();
        let mut panel = Panel {
            state: TextEntryPanelState::new(case.props.initial_value.as_deref().unwrap_or("")),
            props: case.props.clone(),
        };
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
        let initial_value = case.props.initial_value.as_deref().unwrap_or("");
        let mut keys = KeyCase {
            case: case.name.clone(),
            props: json!({ "initialValue": initial_value }),
            calls: Vec::new(),
            state: panel.recorded_state(ink.focused),
            steps: Vec::new(),
        };
        check_frame(
            report,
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
                report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &view(&panel.props(ink.focused), &panel.state, theme),
                case.columns,
                &step.frame,
            );
            keys.steps.push(KeyStep {
                keys: step.write.clone(),
                wait: step.wait as u64,
                calls: recorded_calls(got),
                state: panel.recorded_state(ink.focused),
            });
        }
        recorded.push(keys);
    }
    (live_differs, recorded)
}

#[test]
fn text_entry_panel_frames_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_generic_text_entry_panel.json");
    let mut report = Report::default();
    report.check(
        || "measured rows".to_string(),
        measure_text_entry_panel_rows(),
        golden.measured_rows,
    );
    let (live_differs, recorded) = replay(&mut report, &golden.cases);
    eprintln!("{live_differs} recorded frames differ in the live instance's cached layout");
    report.finish("panels_generic_text_entry_panel");
    record("ui/text_entry_panel", &recorded);
}

#[test]
fn text_entry_panel_surrogate_halves_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_generic_text_entry_panel.json");
    let mut report = Report::default();
    let (_, recorded) = replay(&mut report, &golden.surrogates);
    report.finish("panels_generic_text_entry_panel surrogates");
    record("ui/text_entry_panel/surrogates", &recorded);
}
