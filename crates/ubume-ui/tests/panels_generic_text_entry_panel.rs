//! Replays the text prompt goldens dumped by `parity/ui/panels_generic_text_entry_panel.ts`:
//! every frame the reference's Ink drew, cell for cell, and the callbacks after every key.

mod panel_support;

use panel_support::{Driven, InkInput, check_frame, theme};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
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
/// from a fresh layout.
fn replay(report: &mut Report, cases: &[Case]) -> usize {
    let mut live_differs = 0;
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
                got,
                step.calls.clone(),
            );
            check_frame(
                report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &view(&panel.props(ink.focused), &panel.state, theme),
                case.columns,
                &step.frame,
            );
        }
    }
    live_differs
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
    let live_differs = replay(&mut report, &golden.cases);
    eprintln!("{live_differs} recorded frames differ in the live instance's cached layout");
    report.finish("panels_generic_text_entry_panel");
}

#[test]
fn text_entry_panel_surrogate_halves_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_generic_text_entry_panel.json");
    let mut report = Report::default();
    replay(&mut report, &golden.surrogates);
    report.finish("panels_generic_text_entry_panel surrogates");
}
