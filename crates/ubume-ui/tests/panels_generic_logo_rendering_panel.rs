//! Replays the logo rendering picker goldens dumped by
//! `parity/ui/panels_generic_logo_rendering_panel.ts`: every frame the reference's Ink drew,
//! cell for cell, and the callbacks after every key.

mod panel_support;

use panel_support::{Driven, InkInput, Recorded, StepFrame, check_frame, theme};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::config::settings::{
    StartupHeaderMiddleLine, StartupLogoRendering, StartupLogoStyle,
};
use ubume_core::terminal::startup_graphics::{GraphicsCapabilities, NO_GRAPHICS};
use ubume_json::Tri;
use ubume_layout::Element;
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::{LayoutMode, PanelLayout};
use ubume_ui::panels::logo_rendering_panel::{
    LogoRenderingPanelAction, LogoRenderingPanelProps, LogoRenderingPanelState, view,
};
use ubume_ui::timeline::measure::startup_branding_rows::{IntroDetails, IntroRenderTimelineItem};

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

fn layout_mode(mode: Mode) -> LayoutMode {
    match mode {
        Mode::Compact => LayoutMode::Compact,
        Mode::Regular => LayoutMode::Regular,
        Mode::Expanded => LayoutMode::Expanded,
    }
}

fn panel_layout(json: &PanelLayoutJson) -> PanelLayout {
    PanelLayout {
        mode: layout_mode(json.mode),
        available_rows: json.available_rows,
        available_cols: json.available_cols,
    }
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct IntroJson {
    version: String,
    layout_mode: Mode,
    auth_label: String,
    workspace_label: String,
    #[serde(default)]
    provider_label: Tri<String>,
    #[serde(default)]
    startup_model_label: Tri<String>,
    #[serde(default)]
    usage_label: Tri<String>,
    #[serde(default)]
    workspace_path: Tri<String>,
    logo_style: Option<String>,
    middle_line: Option<String>,
}

fn item(json: &IntroJson) -> IntroRenderTimelineItem {
    IntroRenderTimelineItem {
        key: "startup-preview".into(),
        padded: false,
        intro: IntroDetails {
            version: json.version.clone(),
            layout_mode: layout_mode(json.layout_mode),
            startup_header_mode: None,
            auth_label: json.auth_label.clone(),
            workspace_label: json.workspace_label.clone(),
            provider_label: json.provider_label.clone(),
            model_label: Tri::Absent,
            middle_line: json
                .middle_line
                .as_deref()
                .map(|id| StartupHeaderMiddleLine::from_id(id).expect("known middle line")),
            startup_model_label: json.startup_model_label.clone(),
            usage_label: json.usage_label.clone(),
            workspace_path: json.workspace_path.clone(),
            logo_style: json
                .logo_style
                .as_deref()
                .map(|id| StartupLogoStyle::from_id(id).expect("known logo style")),
            logo_size: Tri::Absent,
            header_layout: None,
        },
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
    value: String,
    intro: IntroJson,
    animation: bool,
    no_animation_env: bool,
    color_depth: Option<u32>,
    capabilities: Option<GraphicsCapabilities>,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

/// The panel with the props it is drawn with.
#[derive(Clone)]
struct Panel {
    state: LogoRenderingPanelState,
    value: StartupLogoRendering,
    item: IntroRenderTimelineItem,
    animation: bool,
    animation_disabled: bool,
    capabilities: GraphicsCapabilities,
    color_depth: Option<u32>,
    layout: Option<PanelLayout>,
    theme: String,
}

impl Panel {
    fn props(&self, focused: bool) -> LogoRenderingPanelProps<'_> {
        LogoRenderingPanelProps {
            value: self.value,
            item: &self.item,
            animation: self.animation,
            animation_disabled: self.animation_disabled,
            capabilities: &self.capabilities,
            color_depth: self.color_depth,
            focused,
        }
    }

    /// React's commit after a draw; returns whether a focusable part mounted.
    fn commit(&mut self, now: f64) -> bool {
        let mut state = self.state.clone();
        let commit = state.commit(
            &self.props(true),
            self.layout.as_ref(),
            theme(&self.theme),
            None,
            now,
        );
        self.state = state;
        commit.focus
    }

    fn draw(&self, focused: bool) -> Element {
        view(
            &self.props(focused),
            &self.state,
            theme(&self.theme),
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
        // Ink's focus manager: Tab and Shift+Tab move focus to the next focusable, and the
        // list (or the preview-only screen) is the only one.
        if key.tab {
            *focus = true;
        }
        let props = rendered.props(focused);
        let mut state = self.state.clone();
        let actions = state.input(&rendered.state, input, key, &props, self.layout.as_ref());
        self.state = state;
        actions
            .into_iter()
            .map(|action| match action {
                LogoRenderingPanelAction::Select(value) => json!(format!("select:{}", value.id())),
                LogoRenderingPanelAction::Cancel => json!("cancel"),
            })
            .collect()
    }

    fn after_draw(&mut self, focus: &mut bool, now: f64) -> Vec<Value> {
        // A list or preview-only screen that mounts takes the focus (autoFocus).
        if self.commit(now) {
            *focus = true;
        }
        Vec::new()
    }

    fn deadline(&self) -> Option<f64> {
        self.state.next_deadline()
    }

    fn fire(&mut self, now: f64) -> Vec<Value> {
        if self.state.fire(now) {
            self.commit(now);
        }
        Vec::new()
    }
}

#[test]
fn logo_rendering_panel_frames_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_generic_logo_rendering_panel.json");
    let mut report = Report::default();
    for case in &golden.cases {
        let value = StartupLogoRendering::from_id(&case.value).expect("known renderer");
        let mut panel = Panel {
            state: LogoRenderingPanelState::new(value),
            value,
            item: item(&case.intro),
            animation: case.animation,
            animation_disabled: case.no_animation_env,
            capabilities: case.capabilities.clone().unwrap_or(NO_GRAPHICS),
            color_depth: case.color_depth,
            layout: case.panel_layout.as_ref().map(panel_layout),
            theme: case.theme.clone(),
        };
        let mut ink = InkInput::new();
        panel.commit(ink.now);
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        report.check(
            || what("initial calls"),
            Vec::<Value>::new(),
            case.initial.calls.clone(),
        );
        check_frame(
            &mut report,
            || what("initial"),
            &panel.draw(ink.focused),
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
                &panel.draw(ink.focused),
                case.columns,
                &step.frame,
            );
        }
    }
    report.finish("panels_generic_logo_rendering_panel");
}
