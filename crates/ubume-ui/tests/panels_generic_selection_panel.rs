//! Replays the selection panel goldens dumped by `parity/ui/panels_generic_selection_panel.ts`:
//! every frame the reference's Ink drew, cell for cell, and the callbacks after every key and
//! re-render.

mod panel_support;

use panel_support::{Driven, InkInput, Recorded, StepFrame, check_frame, theme};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::{LayoutMode, PanelLayout};
use ubume_ui::panels::selection_panel::{
    SelectionItem, SelectionPanelAction, SelectionPanelProps, SelectionPanelState, view,
};

#[derive(Deserialize, Clone)]
struct ItemJson {
    label: String,
    value: String,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PropsJson {
    title: String,
    subtitle: String,
    items: Vec<ItemJson>,
    initial_value: Option<String>,
    replay: bool,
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
    props: PropsJson,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rerender {
    props: PropsJson,
    cols: usize,
    rows: usize,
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
    props: PropsJson,
    initial: Recorded,
    frames: Vec<RerunFrame>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
    reruns: Vec<Rerun>,
}

fn items(props: &PropsJson) -> Vec<SelectionItem> {
    props
        .items
        .iter()
        .map(|item| SelectionItem::new(item.label.clone(), item.value.clone()))
        .collect()
}

/// The panel with the props it was last drawn with.
#[derive(Clone)]
struct Panel {
    state: SelectionPanelState,
    title: String,
    subtitle: String,
    items: Vec<SelectionItem>,
    replay: bool,
    layout: Option<PanelLayout>,
}

impl Panel {
    fn mount(props: &PropsJson, layout: Option<PanelLayout>) -> Panel {
        let items = items(props);
        let state = SelectionPanelState::new(&items, props.initial_value.as_deref());
        let mut panel = Panel {
            state,
            title: props.title.clone(),
            subtitle: props.subtitle.clone(),
            items,
            replay: props.replay,
            layout,
        };
        panel.effects();
        panel
    }

    fn props(&self, focused: bool) -> SelectionPanelProps<'_> {
        SelectionPanelProps {
            title: &self.title,
            subtitle: &self.subtitle,
            items: &self.items,
            replay: self.replay,
            focused,
        }
    }

    fn effects(&mut self) {
        let layout = self.layout;
        let props = SelectionPanelProps {
            title: "",
            subtitle: "",
            items: &self.items,
            replay: self.replay,
            focused: true,
        };
        self.state.sync_effects(&props, layout.as_ref());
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

fn calls(actions: Vec<SelectionPanelAction>) -> Vec<Value> {
    actions
        .into_iter()
        .map(|action| match action {
            SelectionPanelAction::Select(value) => json!(format!("select:{value}")),
            SelectionPanelAction::Highlight(value) => json!(format!("highlight:{value}")),
            SelectionPanelAction::Cancel => json!("cancel"),
            SelectionPanelAction::Replay => json!("replay"),
        })
        .collect()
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
        let layout = rendered.layout;
        calls(
            self.state
                .input(&rendered.state, input, key, &props, layout.as_ref()),
        )
    }

    fn after_draw(&mut self, _focus: &mut bool, _now: f64) -> Vec<Value> {
        self.effects();
        Vec::new()
    }
}

#[test]
fn selection_panel_frames_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_generic_selection_panel.json");
    let mut report = Report::default();
    for case in &golden.cases {
        let mut panel = Panel::mount(&case.props, case.panel_layout.as_ref().map(panel_layout));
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
        let mut panel = Panel::mount(&rerun.props, Some(panel_layout(&rerun.panel_layout)));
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
            let mut got = Vec::new();
            if let Some(rerender) = &step.rerender {
                panel.items = items(&rerender.props);
                panel.layout = Some(panel_layout(&rerender.panel_layout));
                columns = ubume_ui::layout::content_width(Some(rerender.cols as u16));
                let _ = rerender.rows;
                panel.effects();
            }
            got.extend(ink.step(&mut panel, step.write.as_deref(), step.wait));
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
    report.finish("panels_generic_selection_panel");
}

// The colocated reference test, `SelectionPanel.test.tsx`.

mod reference {
    use super::panel_support::theme;
    use ubume_core::config::settings::AVAILABLE_THEMES;
    use ubume_layout::render_to_string;
    use ubume_term::input::parse_input;
    use ubume_ui::layout::{LayoutMode, PanelLayout};
    use ubume_ui::panels::selection_panel::{
        SelectionItem, SelectionPanelAction, SelectionPanelProps, SelectionPanelState, view,
    };

    fn strip(text: &str) -> String {
        regex::Regex::new("\u{1b}\\[[0-?]*[ -/]*[@-~]")
            .map(|pattern| pattern.replace_all(text, "").into_owned())
            .unwrap_or_default()
    }

    #[test]
    fn selection_panel_at_100x22_shows_every_registered_theme_and_previews_movement() {
        let items: Vec<SelectionItem> = AVAILABLE_THEMES
            .iter()
            .map(|(id, label)| SelectionItem::new(*label, *id))
            .collect();
        let layout = PanelLayout {
            mode: LayoutMode::Compact,
            available_rows: 12,
            available_cols: 96,
        };
        let props = SelectionPanelProps {
            title: "Select visual theme",
            subtitle: "Use arrows",
            items: &items,
            replay: false,
            focused: true,
        };
        let mut state = SelectionPanelState::new(&items, Some("ocean"));
        state.sync_effects(&props, Some(&layout));
        let text = strip(&render_to_string(
            &view(&props, &state, theme("purple"), Some(&layout)),
            100,
        ));
        for (_, label) in AVAILABLE_THEMES {
            assert!(text.contains(label), "{label} missing from\n{text}");
        }
        assert!(text.contains("> Deep Oceanic"));

        let up = parse_input("\u{1b}[A");
        let rendered = state.clone();
        let actions = state.input(&rendered, &up.input, &up.key, &props, Some(&layout));
        assert_eq!(
            actions.last(),
            Some(&SelectionPanelAction::Highlight("gruvbox".into()))
        );
    }
}
