//! Replays `golden/ui/composer_frames_*.json`, dumped by `parity/ui/composer_frames.ts`: the
//! composer drawn by the reference's Ink for a sweep of props, drafts, cursors, themes and
//! terminal sizes, compared cell for cell (the cursor cell included), together with the row
//! measurement the application budgets with.

mod panel_support;

use serde::Deserialize;
use ubume_core::provider_runtime::context_metadata::ModelSpec;
use ubume_core::session::types::{ExternalCliStatus, UiState};
use ubume_layout::render_to_string;
use ubume_testkit::{Report, golden_dir, load_golden};
use ubume_ui::chrome::bottom_composer::view;
use ubume_ui::chrome::composer::composer_model::{
    BottomComposerProps, InterruptHint, fallback_model_spec, measure_bottom_composer_rows,
};
use ubume_ui::chrome::composer::use_composer_input::ComposerState;
use ubume_ui::chrome::status_indicators::StatusAnimationFlags;
use ubume_ui::layout::{Layout, LayoutMode};

#[derive(Deserialize, Debug, Clone)]
struct LayoutJson {
    cols: usize,
    rows: usize,
    mode: String,
}

/// The props as the script passed them to the reference; absent ones take the defaults.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
struct PropsJson {
    layout: LayoutJson,
    ui_state: UiState,
    #[serde(default)]
    interrupt_hint: Option<String>,
    #[serde(default)]
    queue_count: Option<usize>,
    #[serde(default)]
    queue_paused: Option<bool>,
    #[serde(default)]
    permission_pending: Option<bool>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    plan_mode: Option<bool>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    reasoning_level: Option<String>,
    #[serde(default)]
    footer_model_display: Option<String>,
    #[serde(default)]
    context_display: Option<String>,
    #[serde(default)]
    show_context: Option<bool>,
    #[serde(default)]
    tokens_used: Option<f64>,
    #[serde(default)]
    model_spec: Option<ModelSpec>,
    #[serde(default)]
    show_busy_loader: Option<bool>,
    #[serde(default)]
    active_provider_id: Option<String>,
    #[serde(default)]
    external_cli_status: Option<String>,
    #[serde(default)]
    theme_name: Option<String>,
    value: String,
    cursor: usize,
    #[serde(default)]
    width: Option<usize>,
    #[serde(default)]
    input_enabled: Option<bool>,
}

#[derive(Deserialize, Debug, Clone, Copy, Default)]
#[serde(rename_all = "camelCase")]
struct EnvJson {
    #[serde(default)]
    static_status: bool,
    #[serde(default)]
    no_color: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    cols: usize,
    inherited: String,
    focused: bool,
    env: EnvJson,
    props: PropsJson,
    measured: usize,
    drawn: usize,
    frame: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    measure_mismatches: usize,
    cases: Vec<Case>,
}

fn layout_mode(id: &str) -> LayoutMode {
    match id {
        "compact" => LayoutMode::Compact,
        "regular" => LayoutMode::Regular,
        "expanded" => LayoutMode::Expanded,
        other => panic!("layout mode {other}"),
    }
}

/// The composer's props for a recorded case.
fn props(json: &PropsJson, focused: bool, env: EnvJson) -> BottomComposerProps {
    let layout = Layout {
        cols: json.layout.cols,
        rows: json.layout.rows,
        mode: layout_mode(&json.layout.mode),
    };
    let mut props = BottomComposerProps::new(layout, json.ui_state.clone());
    props.interrupt_hint = json
        .interrupt_hint
        .as_deref()
        .map(|id| InterruptHint::from_id(id).expect("interrupt hint"));
    props.queue_count = json.queue_count.unwrap_or(0);
    props.queue_paused = json.queue_paused.unwrap_or(false);
    props.permission_pending = json.permission_pending.unwrap_or(false);
    props.mode = json.mode.clone().unwrap_or_default();
    props.plan_mode = json.plan_mode.unwrap_or(false);
    props.model = json.model.clone().unwrap_or_default();
    props.reasoning_level = json.reasoning_level.clone().unwrap_or_default();
    props.footer_model_display = json.footer_model_display.clone();
    props.context_display = json.context_display.clone();
    props.show_context = json.show_context.unwrap_or(false);
    props.tokens_used = json.tokens_used.unwrap_or(0.0);
    props.model_spec = json.model_spec.clone().unwrap_or_else(fallback_model_spec);
    props.show_busy_loader = json.show_busy_loader.unwrap_or(true);
    props.active_provider_id = json.active_provider_id.clone().unwrap_or_default();
    props.external_cli_status = json
        .external_cli_status
        .as_deref()
        .map(|id| ExternalCliStatus::from_id(id).expect("cli status"));
    props.theme_name = json
        .theme_name
        .clone()
        .unwrap_or_else(|| "purple".to_string());
    props.value = json.value.clone();
    props.cursor = json.cursor;
    props.width = json.width.unwrap_or(layout.cols);
    props.input_enabled = json.input_enabled.unwrap_or(true);
    props.focused = focused;
    props.status_flags = StatusAnimationFlags {
        static_status: env.static_status,
        no_color: env.no_color,
    };
    props
}

#[test]
fn composer_frames_match_reference() {
    let mut report = Report::default();
    let mut reference_mismatches = Vec::new();
    let mut part = 0;
    while golden_dir("ui")
        .join(format!("composer_frames_{part}.json"))
        .exists()
    {
        let golden: Golden = load_golden("ui", &format!("composer_frames_{part}.json"));
        if part == 0 {
            reference_mismatches.push(golden.measure_mismatches);
        }
        for (index, case) in golden.cases.iter().enumerate() {
            let props = props(&case.props, case.focused, case.env);
            let state = ComposerState::new(&props);
            let inherited = panel_support::theme(&case.inherited);
            let element = view(&props, &state, inherited, 0.0);
            let what = || {
                format!(
                    "part {part} case {index}: {}x{} width {} inherited {} focused {} {:?}",
                    case.props.layout.cols,
                    case.props.layout.rows,
                    props.width,
                    case.inherited,
                    case.focused,
                    case.props
                )
            };
            panel_support::check_frame(&mut report, what, &element, case.cols, &case.frame);
            report.check(
                || format!("{} measure", what()),
                measure_bottom_composer_rows(&props.measure_params()),
                case.measured,
            );
            let drawn = render_to_string(&element, case.cols);
            let rows = if drawn.is_empty() {
                0
            } else {
                drawn.split('\n').count()
            };
            report.check(|| format!("{} rows drawn", what()), rows, case.drawn);
        }
        part += 1;
    }
    assert!(part > 0, "no composer frame goldens");
    report.finish("composer_frames");
}
