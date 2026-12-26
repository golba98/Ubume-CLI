//! Replays the preferences panel goldens dumped by
//! `parity/ui/panels_generic_preferences_panel.ts`: every frame the reference's Ink drew, cell
//! for cell, and the callbacks after every key and re-render.

mod panel_support;

use panel_support::{Driven, InkInput, Recorded, StepFrame, check_frame, theme};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::{LayoutMode, PanelLayout};
use ubume_ui::panels::preferences_panel::{
    PreferencesEntry, PreferencesPanelAction, PreferencesPanelProps, PreferencesPanelState,
    PreferencesTarget, view,
};

#[derive(Deserialize, Clone)]
struct EntryJson {
    id: String,
    label: String,
    value: String,
    section: Option<String>,
    target: String,
}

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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    name: String,
    theme: String,
    cols: usize,
    rows: usize,
    columns: usize,
    panel_layout: Option<PanelLayoutJson>,
    entries: Vec<EntryJson>,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rerender {
    entries: Vec<EntryJson>,
    cols: usize,
    panel_layout: PanelLayoutJson,
}

#[derive(Deserialize)]
struct RerunFrame {
    rerender: Option<Rerender>,
    write: Option<String>,
    wait: f64,
    frame: String,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rerun {
    theme: String,
    columns: usize,
    panel_layout: PanelLayoutJson,
    entries: Vec<EntryJson>,
    initial: Recorded,
    frames: Vec<RerunFrame>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
    reruns: Vec<Rerun>,
}

fn entries(json: &[EntryJson]) -> Vec<PreferencesEntry> {
    json.iter()
        .map(|entry| PreferencesEntry {
            id: entry.id.clone(),
            label: entry.label.clone(),
            value: entry.value.clone(),
            section: entry.section.clone(),
            target: PreferencesTarget::from_id(&entry.target)
                .unwrap_or_else(|| panic!("unknown target {}", entry.target)),
        })
        .collect()
}

/// The panel with the props it was last drawn with.
#[derive(Clone)]
struct Panel {
    state: PreferencesPanelState,
    entries: Vec<PreferencesEntry>,
    layout: Option<PanelLayout>,
}

impl Panel {
    fn mount(entries: Vec<PreferencesEntry>, layout: Option<PanelLayout>) -> Panel {
        let mut panel = Panel {
            state: PreferencesPanelState::new(),
            entries,
            layout,
        };
        panel.sync();
        panel
    }

    fn props(&self, focused: bool) -> PreferencesPanelProps<'_> {
        PreferencesPanelProps {
            entries: &self.entries,
            focused,
        }
    }

    fn sync(&mut self) {
        self.state.sync_render(&self.entries, self.layout.as_ref());
    }

    fn draw(&self, focused: bool, theme_name: &str) -> ubume_layout::Element {
        view(
            &self.props(focused),
            &self.state,
            theme(theme_name),
            self.layout.as_ref(),
        )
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
        // panel is the only one.
        if key.tab {
            *focus = true;
        }
        let props = rendered.props(focused);
        self.state
            .input(
                &rendered.state,
                input,
                key,
                &props,
                rendered.layout.as_ref(),
            )
            .into_iter()
            .map(|action| match action {
                PreferencesPanelAction::Select(entry) => {
                    let mut object = json!({
                        "id": entry.id,
                        "label": entry.label,
                        "value": entry.value,
                        "target": entry.target.id(),
                    });
                    if let (Some(section), Some(map)) = (entry.section, object.as_object_mut()) {
                        map.insert("section".into(), json!(section));
                    }
                    json!({ "select": object })
                }
                PreferencesPanelAction::Cancel => json!("cancel"),
            })
            .collect()
    }

    fn after_draw(&mut self, _focus: &mut bool, _now: f64) -> Vec<Value> {
        self.sync();
        Vec::new()
    }
}

#[test]
fn preferences_panel_frames_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_generic_preferences_panel.json");
    let mut report = Report::default();
    for case in &golden.cases {
        let mut panel = Panel::mount(
            entries(&case.entries),
            case.panel_layout.as_ref().map(panel_layout),
        );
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
            &mut report,
            || what("initial"),
            &panel.draw(ink.focused, &case.theme),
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
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &panel.draw(ink.focused, &case.theme),
                case.columns,
                &step.frame,
            );
        }
    }
    for rerun in &golden.reruns {
        let mut panel = Panel::mount(
            entries(&rerun.entries),
            Some(panel_layout(&rerun.panel_layout)),
        );
        let mut columns = rerun.columns;
        let mut ink = InkInput::new();
        let what = |step: &str| format!("rerun {} {step}", rerun.theme);
        check_frame(
            &mut report,
            || what("initial"),
            &panel.draw(ink.focused, &rerun.theme),
            columns,
            &rerun.initial.frame,
        );
        for (index, step) in rerun.frames.iter().enumerate() {
            if let Some(rerender) = &step.rerender {
                panel.entries = entries(&rerender.entries);
                panel.layout = Some(panel_layout(&rerender.panel_layout));
                columns = ubume_ui::layout::content_width(Some(rerender.cols as u16));
                panel.sync();
            }
            let got = ink.step(&mut panel, step.write.as_deref(), step.wait);
            report.check(
                || what(&format!("calls after step {index} {:?}", step.write)),
                got,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &panel.draw(ink.focused, &rerun.theme),
                columns,
                &step.frame,
            );
        }
    }
    report.finish("panels_generic_preferences_panel");
}
