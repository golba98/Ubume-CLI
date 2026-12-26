//! Replays the header frame goldens dumped by `parity/ui/chrome_top_header_frames.ts` cell
//! for cell, with the reference's measurement of each case, and ports the reference's
//! `TopHeader.test.tsx`.

mod panel_support;

use std::collections::BTreeMap;

use panel_support::{check_frame, theme};
use serde::Deserialize;
use serde_json::Value;
use ubume_core::codex::codex_auth::CodexAuthState;
use ubume_core::config::runtime_types::RuntimeSummary;
use ubume_core::config::settings::{
    APP_VERSION, HeaderConfig, WorkspaceDisplayMode, format_workspace_display_path,
};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_layout::{BoxNode, Element, FlexDirection, render};
use ubume_testkit::{Report, load_golden};
use ubume_ui::chrome::top_header::{
    HEADER_WORDMARK_LINES, HeaderHeroMode, TopHeaderProps, UpdateAvailableInfo,
    get_header_hero_layout, measure_top_header_rows, select_header_logo,
    shorten_header_workspace_label, view,
};
use ubume_ui::layout::{Layout, LayoutMode, create_layout_snapshot};
use ubume_ui::render::logo_variants::{LOGO_LARGE, LOGO_LARGE_MIN_COLS};
use ubume_ui::theme::Theme;

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Null => None,
        Value::Number(number) => number.as_f64(),
        Value::String(text) => Some(match text.as_str() {
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            other => panic!("not a number: {other}"),
        }),
        other => panic!("not a number: {other}"),
    }
}

#[derive(Deserialize)]
struct LayoutJson {
    cols: usize,
    rows: usize,
    mode: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateJson {
    latest_version: String,
    current_version: String,
    update_command: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PropsJson {
    auth_state: CodexAuthState,
    workspace_label: String,
    layout: LayoutJson,
    provider_label: Option<String>,
    header_config: HeaderConfig,
    update_available: Option<UpdateJson>,
    available_rows: Value,
    available_columns: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    variant: String,
    theme: String,
    env: BTreeMap<String, String>,
    wrap_width: Option<f64>,
    wrap_row: bool,
    columns: usize,
    props: PropsJson,
    frame: String,
    measured: usize,
    mode: String,
    drawn: usize,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

fn layout_mode(mode: &str) -> LayoutMode {
    match mode {
        "compact" => LayoutMode::Compact,
        "regular" => LayoutMode::Regular,
        "expanded" => LayoutMode::Expanded,
        other => panic!("unknown layout mode {other}"),
    }
}

/// The rows an element draws at `columns`.
fn drawn_rows(element: &Element, columns: usize) -> usize {
    render(element, columns).len()
}

fn replay(name: &str, report: &mut Report, agreeing: &mut usize) {
    let golden: Golden = load_golden("ui", &format!("chrome_top_header_frames_{name}.json"));
    for (index, case) in golden.cases.iter().enumerate() {
        let props = &case.props;
        let summary = props.provider_label.as_ref().map(|label| RuntimeSummary {
            provider_label: label.clone(),
            ..RuntimeSummary::default()
        });
        let update = props
            .update_available
            .as_ref()
            .map(|update| UpdateAvailableInfo {
                latest_version: update.latest_version.clone(),
                current_version: update.current_version.clone(),
                update_command: update.update_command.clone(),
            });
        let layout = Layout {
            cols: props.layout.cols,
            rows: props.layout.rows,
            mode: layout_mode(&props.layout.mode),
        };
        let header_props = TopHeaderProps {
            auth_state: props.auth_state,
            workspace_label: &props.workspace_label,
            layout,
            runtime_summary: summary.as_ref(),
            header_config: props.header_config,
            update_available: update.as_ref(),
            available_rows: number(&props.available_rows),
            available_columns: number(&props.available_columns),
        };
        let env = Env::from_pairs(Platform::Linux, case.env.iter());
        let header = view(&header_props, theme(&case.theme), &env);
        let element: Option<Element> = match case.wrap_width {
            None => header,
            Some(width) => {
                let mut wrapper = BoxNode::new();
                if !case.wrap_row {
                    wrapper = wrapper.flex_direction(FlexDirection::Column);
                }
                let wrapper = wrapper.width(width);
                Some(match header {
                    Some(header) => wrapper.child(header).into(),
                    None => wrapper.into(),
                })
            }
        };
        let what = || {
            format!(
                "{name} case {index} {} {} {}x{} {} auth {} ws {:?} provider {:?} update {} rows {} cols {} env {:?}",
                case.variant,
                case.theme,
                props.layout.cols,
                props.layout.rows,
                props.layout.mode,
                props.auth_state.id(),
                props.workspace_label,
                props.provider_label,
                props.update_available.is_some(),
                props.available_rows,
                props.available_columns,
                case.env
            )
        };
        let drawn = match &element {
            Some(element) => {
                check_frame(report, what, element, case.columns, &case.frame);
                drawn_rows(element, case.columns)
            }
            None => {
                report.check(what, String::new(), case.frame.clone());
                0
            }
        };
        let measured = measure_top_header_rows(
            &header_props.layout,
            &header_props.header_config,
            update.is_some(),
            header_props.available_rows,
            header_props.available_columns,
            &env,
        );
        let mode = get_header_hero_layout(
            &header_props.layout,
            &header_props.header_config,
            update.is_some(),
            header_props.available_rows,
            header_props.available_columns,
            &env,
        )
        .mode;
        report.check(
            || format!("{} measured/drawn/mode", what()),
            (measured, drawn, mode.id()),
            (case.measured, case.drawn, case.mode.as_str()),
        );
        // Where the reference's measurement predicts its drawing, the port's must too.
        if case.measured == case.drawn {
            *agreeing += 1;
            report.check(
                || format!("{} measured equals drawn", what()),
                measured,
                drawn,
            );
        }
    }
}

#[test]
fn header_frames_match_the_reference() {
    let mut report = Report::default();
    let mut agreeing = 0;
    for name in ["bare", "main", "overlay", "region"] {
        replay(name, &mut report, &mut agreeing);
    }
    assert!(
        agreeing > 1000,
        "only {agreeing} cases where measure equals draw"
    );
    report.finish("header frames");
}

// ---- The reference's TopHeader.test.tsx ----

const WORKSPACE: &str = "C:\\Development\\1-JavaScript\\13-Custom CLI";

fn with_auth() -> HeaderConfig {
    HeaderConfig {
        show_auth_status: true,
        show_context: true,
        ..HeaderConfig::default()
    }
}

fn mock_update() -> UpdateAvailableInfo {
    UpdateAvailableInfo {
        latest_version: "1.0.3".to_string(),
        current_version: "1.0.2".to_string(),
        update_command: None,
    }
}

fn snapshot(cols: u16, rows: u16) -> Layout {
    create_layout_snapshot(Some(cols), Some(rows), None).layout()
}

fn env() -> Env {
    Env::new(Platform::Linux)
}

fn hero_mode(cols: u16, rows: u16) -> HeaderHeroMode {
    get_header_hero_layout(
        &snapshot(cols, rows),
        &HeaderConfig::default(),
        false,
        None,
        None,
        &env(),
    )
    .mode
}

struct Render<'a> {
    cols: u16,
    auth: CodexAuthState,
    workspace: &'a str,
    config: HeaderConfig,
    update: Option<UpdateAvailableInfo>,
    summary: RuntimeSummary,
    env: Env,
}

impl Render<'_> {
    fn new(cols: u16) -> Render<'static> {
        Render {
            cols,
            auth: CodexAuthState::Authenticated,
            workspace: WORKSPACE,
            config: HeaderConfig::default(),
            update: None,
            summary: RuntimeSummary {
                provider_label: "Ubume Core".to_string(),
                ..RuntimeSummary::default()
            },
            env: env(),
        }
    }

    /// The header's rows as plain text, drawn alone at the terminal width (as the
    /// reference's tests draw it in a 40-row terminal).
    fn rows(&self) -> Vec<String> {
        let props = TopHeaderProps {
            auth_state: self.auth,
            workspace_label: self.workspace,
            layout: snapshot(self.cols, 40),
            runtime_summary: Some(&self.summary),
            header_config: self.config,
            update_available: self.update.as_ref(),
            available_rows: None,
            available_columns: None,
        };
        match view(&props, Theme::built_in("purple").unwrap(), &self.env) {
            Some(element) => render(&element, usize::from(self.cols))
                .iter()
                .map(|line| line.text())
                .collect(),
            None => Vec::new(),
        }
    }

    fn text(&self) -> String {
        self.rows().join("\n")
    }
}

fn has_block_glyph(text: &str) -> bool {
    text.chars().any(|c| "█╔╗╚╝═║".contains(c))
}

fn brand() -> String {
    format!("Ubume v{APP_VERSION}")
}

#[test]
fn full_mode_renders_wordmark_at_wide_terminal() {
    let output = Render {
        config: with_auth(),
        ..Render::new(140)
    }
    .text();
    assert_eq!(hero_mode(140, 40), HeaderHeroMode::Wide);
    assert!(has_block_glyph(&output));
    assert!(output.contains(&brand()));
    assert!(output.contains("Authenticated"));
    assert!(output.contains("Workspace: C:\\Development\\1-JavaScript\\13-Custom CLI"));
    assert!(output.contains("Provider: Ubume Core"));
    for absent in [
        "Model:",
        "Context:",
        "Reasoning:",
        "Runtime:",
        "Net:",
        "Roots:",
        "FULL AUTO",
        "Workspace write",
        "On request",
    ] {
        assert!(!output.contains(absent), "{absent} must not appear");
    }
}

#[test]
fn local_dev_channel_makes_header_version_obvious() {
    let output = Render {
        config: with_auth(),
        env: Env::from_pairs(Platform::Linux, [("UBUME_CHANNEL", "local-dev")]),
        ..Render::new(130)
    }
    .text();
    assert!(output.contains(&format!("Ubume v{APP_VERSION}-dev local")));
}

#[test]
fn wide_header_centers_metadata_beside_the_logo_with_a_clear_column_gap() {
    let rows = Render {
        config: with_auth(),
        ..Render::new(140)
    }
    .rows();
    let first_logo_row = rows
        .iter()
        .position(|row| row.chars().any(|c| "█▀▄".contains(c)))
        .expect("logo should render");
    let brand_row = rows.iter().position(|row| row.contains(&brand())).unwrap();
    let workspace_row = rows
        .iter()
        .position(|row| row.contains("Workspace:"))
        .unwrap();
    assert!(brand_row >= first_logo_row && brand_row <= first_logo_row + 2);
    assert_eq!(workspace_row, brand_row + 2);
    assert!(rows[brand_row].find(&brand()).unwrap() >= 49);
}

#[test]
fn version_and_workspace_metadata_rows_have_a_visible_gap_between_them() {
    let rows = Render {
        config: HeaderConfig {
            show_provider: false,
            show_model: false,
            ..HeaderConfig::default()
        },
        ..Render::new(140)
    }
    .rows();
    let brand_row = rows.iter().position(|row| row.contains(&brand())).unwrap();
    let workspace_row = rows
        .iter()
        .position(|row| row.contains("Workspace:"))
        .unwrap();
    assert!(workspace_row > brand_row + 1);
    assert_eq!(workspace_row, brand_row + 2);
}

#[test]
fn normal_header_keeps_metadata_beside_the_canonical_logo_with_compact_truncation() {
    let rows = Render {
        config: with_auth(),
        workspace: "C:\\Development\\1-JavaScript\\13-Custom CLI\\packages\\really-long-subfolder\\nested\\workspace",
        ..Render::new(100)
    }
    .rows();
    let output = rows.join("\n");
    let brand_row = rows.iter().position(|row| row.contains(&brand())).unwrap();
    let first_logo_row = rows
        .iter()
        .position(|row| row.chars().any(|c| "█▀▄".contains(c)))
        .unwrap();
    let workspace_row = rows.iter().find(|row| row.contains("Workspace:")).unwrap();
    assert_eq!(hero_mode(100, 40), HeaderHeroMode::Medium);
    assert!(brand_row >= first_logo_row && brand_row <= first_logo_row + 2);
    assert!(workspace_row.contains("Workspace: …\\workspace"));
    assert!(!output.contains("____") && !output.contains("/ ___|") && !output.contains("|_|"));
    assert!(rows[brand_row].find(&brand()).unwrap() >= 47);
}

#[test]
fn compact_header_uses_text_only_identity_instead_of_logo_art() {
    let output = Render {
        config: with_auth(),
        ..Render::new(65)
    }
    .text();
    assert_eq!(hero_mode(65, 40), HeaderHeroMode::Compact);
    assert!(output.contains("Ubume"));
    assert!(output.contains(&format!("v{APP_VERSION}")));
    assert!(!has_block_glyph(&output));
    assert!(!output.contains("____"));
}

#[test]
fn header_wordmark_lines_never_contain_metadata_text() {
    let wordmark = HEADER_WORDMARK_LINES.join("\n");
    assert!(!wordmark.contains("Ubume v"));
    assert!(!wordmark.contains("Workspace:"));
    assert!(!wordmark.contains("Auth:"));
}

#[test]
fn normal_mode_renders_canonical_logo_version_and_auth() {
    let output = Render {
        config: with_auth(),
        ..Render::new(105)
    }
    .text();
    assert!(output.contains("██╗"));
    assert!(!output.contains("____"));
    assert!(output.contains(&format!("v{APP_VERSION}")));
    assert!(output.contains("Authenticated"));
    assert!(output.contains("13-Custom CLI"));
    assert!(output.contains("Provider: Ubume Core"));
    for absent in ["Model:", "Context:", "Reasoning:", "Runtime:", "FULL AUTO"] {
        assert!(!output.contains(absent));
    }
}

#[test]
fn micro_mode_renders_version_and_auth() {
    let output = Render {
        config: with_auth(),
        ..Render::new(50)
    }
    .text();
    assert!(output.contains("Ubume"));
    assert!(output.contains(&format!("v{APP_VERSION}")));
    assert!(!has_block_glyph(&output));
    assert!(output.contains("Provider"));
    assert!(!output.contains("Model:"));
    assert!(!output.contains("Context:"));
}

#[test]
fn full_mode_always_shows_wordmark_regardless_of_activity() {
    let output = Render {
        config: with_auth(),
        ..Render::new(180)
    }
    .text();
    assert!(has_block_glyph(&output));
    assert!(output.contains(&brand()));
    assert!(output.contains("Authenticated"));
    assert!(output.contains("Workspace: C:\\Development\\1-JavaScript\\13-Custom CLI"));
    assert!(!output.contains("Runtime:"));
}

#[test]
fn full_mode_renders_checking_for_checking_auth_state() {
    let output = Render {
        config: with_auth(),
        auth: CodexAuthState::Checking,
        ..Render::new(130)
    }
    .text();
    assert!(output.contains("Checking"));
    assert!(!output.contains("Auth: Unknown"));
}

#[test]
fn compact_mode_preserves_workspace_truncation_with_runtime_text() {
    let output = Render {
        workspace: "C:\\Development\\1-JavaScript\\13-Custom CLI\\packages\\really-long-subfolder\\nested\\workspace",
        ..Render::new(80)
    }
    .text();
    assert!(output.contains("Workspace:"));
    assert!(!output.contains("packages\\really-long-subfolder"));
    assert!(output.contains("Provider: Ubume Core"));
    assert!(!output.contains("Model:"));
}

#[test]
fn shortens_long_workspace_paths_to_the_leaf_segment() {
    assert_eq!(
        shorten_header_workspace_label("C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal", 24.0),
        "…\\13-Custom-CLI-Normal"
    );
}

#[test]
fn header_layout_changes_when_width_changes_without_duplicating_the_component() {
    let wide = Render {
        config: with_auth(),
        workspace: "C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal",
        ..Render::new(130)
    };
    let narrower = Render { cols: 100, ..wide };
    let rows = narrower.rows();
    let first_logo_row = rows
        .iter()
        .position(|row| row.chars().any(|c| "█▀▄".contains(c)))
        .unwrap();
    let first_brand_row = rows.iter().position(|row| row.contains(&brand())).unwrap();
    assert_eq!(
        get_header_hero_layout(&snapshot(100, 40), &with_auth(), false, None, None, &env()).mode,
        HeaderHeroMode::Medium
    );
    assert!(first_brand_row >= first_logo_row);
    assert_eq!(rows.iter().filter(|row| row.contains(&brand())).count(), 1);
}

#[test]
fn renders_configured_workspace_display_labels() {
    let root = "C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal";
    let host = Host::new(
        Platform::Win32,
        Env::new(Platform::Win32),
        "C:\\Users\\me",
        root,
    );
    for (mode, expected) in [
        (WorkspaceDisplayMode::Dir, "13-Custom-CLI-Normal"),
        (WorkspaceDisplayMode::Name, "Workspace: Ubume"),
        (WorkspaceDisplayMode::Simple, "13-Custom-CLI-Normal"),
    ] {
        let label = format_workspace_display_path(root, mode, &host);
        let output = Render {
            workspace: &label,
            ..Render::new(130)
        }
        .text();
        assert!(output.contains("Workspace:"), "{mode:?}: {output}");
        assert!(output.contains(expected), "{mode:?}: {output}");
    }
}

#[test]
fn layout_thresholds_select_the_reference_modes() {
    assert_eq!(hero_mode(71, 40), HeaderHeroMode::Compact);
    assert_eq!(hero_mode(60, 40), HeaderHeroMode::Compact);
    assert_eq!(hero_mode(100, 40), HeaderHeroMode::Medium);
    assert_eq!(hero_mode(140, 40), HeaderHeroMode::Wide);
    assert_eq!(hero_mode(70, 40), HeaderHeroMode::Compact);
    assert_eq!(hero_mode(80, 40), HeaderHeroMode::Medium);
    assert_eq!(hero_mode(95, 40), HeaderHeroMode::Medium);
    assert_eq!(hero_mode(94, 40), HeaderHeroMode::Medium);
    assert_eq!(hero_mode(40, 40), HeaderHeroMode::Compact);
    assert_eq!(hero_mode(120, 30), HeaderHeroMode::Medium);
}

#[test]
fn logo_large_rows_never_exceed_the_minimum_columns_needed_to_render_them() {
    for row in LOGO_LARGE {
        assert!(ubume_text::js::utf16_len(row) as f64 <= LOGO_LARGE_MIN_COLS + 4.0);
    }
}

#[test]
fn rows_aware_header_keeps_the_native_wordmark() {
    let hero = get_header_hero_layout(
        &snapshot(100, 21),
        &HeaderConfig::default(),
        false,
        None,
        None,
        &env(),
    );
    assert_eq!(hero.mode, HeaderHeroMode::Medium);
    assert_eq!(hero.logo_rows, LOGO_LARGE.len());
    for (cols, rows) in [(100, 21), (140, 30), (180, 45), (300, 80)] {
        assert_eq!(
            select_header_logo(&snapshot(cols, rows), None, 4, None, &env()),
            LOGO_LARGE
        );
    }
    assert!(select_header_logo(&snapshot(71, 24), None, 4, None, &env()).is_empty());
    assert!(select_header_logo(&snapshot(39, 13), None, 4, None, &env()).is_empty());
}

#[test]
fn compact_mode_is_one_identity_row_and_measurement_matches() {
    let layout = snapshot(40, 40);
    let hero = get_header_hero_layout(&layout, &HeaderConfig::default(), false, None, None, &env());
    assert_eq!(hero.mode, HeaderHeroMode::Compact);
    assert_eq!(hero.compact_hint_rows, 0);
    assert_eq!(
        measure_top_header_rows(&layout, &HeaderConfig::default(), false, None, None, &env()),
        hero.total_rows
    );
}

#[test]
fn compact_mode_renders_a_deliberate_one_line_header_with_accent() {
    let output = Render::new(40).text();
    assert!(output.contains('✦'));
    assert!(!output.contains("Resize to ≥72×24"));
    assert_eq!(output.lines().count(), 1);
}

#[test]
fn no_ascii_logo_compact_header_omits_the_resize_hint_row() {
    let env = Env::from_pairs(Platform::Linux, [("UBUME_NO_ASCII_LOGO", "1")]);
    let hero = get_header_hero_layout(
        &snapshot(120, 40),
        &HeaderConfig::default(),
        false,
        None,
        None,
        &env,
    );
    assert_eq!(hero.mode, HeaderHeroMode::Compact);
    assert_eq!(hero.compact_hint_rows, 0);
}

#[test]
fn side_by_side_modes_with_update_render_the_update_card() {
    for cols in [140, 100] {
        let output = Render {
            config: with_auth(),
            update: Some(mock_update()),
            ..Render::new(cols)
        }
        .text();
        assert!(output.contains('╭') || output.contains('╰'), "{cols}");
        assert!(output.contains("Update available"));
        assert!(output.contains("Ubume v1.0.3"));
        if cols == 140 {
            assert!(output.contains("Using v1.0.2"));
        }
    }
}

#[test]
fn compact_mode_with_update_available_omits_the_update_card() {
    let output = Render {
        config: with_auth(),
        update: Some(mock_update()),
        ..Render::new(65)
    }
    .text();
    assert!(!output.contains('╭') && !output.contains('╰'));
    assert!(!output.contains("Ubume v1.0.3"));
}

#[test]
fn wide_mode_without_update_shows_no_update_notice() {
    let output = Render {
        config: with_auth(),
        ..Render::new(140)
    }
    .text();
    assert!(!output.contains("Update available"));
    assert!(!output.contains('╭') && !output.contains('╰'));
}

#[test]
fn measure_top_header_rows_increases_with_an_update_in_side_by_side_modes() {
    for cols in [140, 100] {
        let layout = snapshot(cols, 40);
        let config = HeaderConfig::default();
        let without = measure_top_header_rows(&layout, &config, false, None, None, &env());
        let with = measure_top_header_rows(&layout, &config, true, None, None, &env());
        assert!(with > without, "{cols}: {with} <= {without}");
    }
}

#[test]
fn eighty_columns_fit_artwork_beside_readable_metadata() {
    assert_eq!(hero_mode(80, 40), HeaderHeroMode::Medium);
    let output = Render {
        config: with_auth(),
        ..Render::new(80)
    }
    .text();
    assert!(has_block_glyph(&output));
    assert!(!output.contains("____"));
    assert!(output.contains("Ubume"));
}

#[test]
fn seventy_columns_select_compact_mode_and_render_no_logo_art() {
    let output = Render {
        config: with_auth(),
        ..Render::new(70)
    }
    .text();
    assert!(!has_block_glyph(&output));
    assert!(output.contains("Ubume"));
}

#[test]
fn canonical_wordmark_renders_at_100_and_140_columns() {
    let output = Render::new(100).text();
    assert!(output.contains("██╗"));
    assert!(!output.contains("____"));
    assert!(has_block_glyph(&Render::new(140).text()));
    assert!(!Render::new(48).text().contains("____"));
}

#[test]
fn model_and_context_lines_never_render_in_the_header() {
    let summary = RuntimeSummary {
        provider_label: "Ubume Core".to_string(),
        model_label: Some("qwen3-27b".to_string()),
        context_label: Some("0 / 128k".to_string()),
        ..RuntimeSummary::default()
    };
    let output = Render {
        workspace: "test-workspace",
        config: HeaderConfig {
            show_model: true,
            show_context: true,
            ..HeaderConfig::default()
        },
        summary,
        ..Render::new(130)
    }
    .text();
    assert!(output.contains("Provider: Ubume Core"));
    assert!(!output.contains("Model:"));
    assert!(!output.contains("Context:"));
    assert!(!output.contains("Context: Unknown"));
    assert!(!output.contains("Context: 0%"));
}

#[test]
fn update_notice_at_100_columns_renders_the_card_in_the_right_column() {
    let output = Render {
        config: with_auth(),
        update: Some(mock_update()),
        ..Render::new(100)
    }
    .text();
    assert_eq!(hero_mode(100, 40), HeaderHeroMode::Medium);
    assert!(output.contains('╭') || output.contains('╰'));
    assert!(output.contains("1.0.3"));
}

#[test]
fn overlay_header_obeys_its_parent_region_independently_of_the_physical_viewport() {
    let layout = snapshot(300, 80);
    let summary = RuntimeSummary {
        provider_label: "Ubume Core".to_string(),
        ..RuntimeSummary::default()
    };
    let update = mock_update();
    for available_columns in [30, 60, 100, 160] {
        for available_rows in [0, 1, 5, 8, 12, 20] {
            let hero = get_header_hero_layout(
                &layout,
                &with_auth(),
                true,
                Some(f64::from(available_rows)),
                Some(f64::from(available_columns)),
                &env(),
            );
            assert!(hero.total_rows <= available_rows as usize);
            let props = TopHeaderProps {
                auth_state: CodexAuthState::Authenticated,
                workspace_label: "/開発/👩🏽‍💻/long-workspace",
                layout,
                runtime_summary: Some(&summary),
                header_config: with_auth(),
                update_available: Some(&update),
                available_rows: Some(f64::from(available_rows)),
                available_columns: Some(f64::from(available_columns)),
            };
            let mut region = BoxNode::new().width(available_columns);
            if let Some(header) = view(&props, Theme::built_in("purple").unwrap(), &env()) {
                region = region.child(header);
            }
            let lines: Vec<String> = render(&region.into(), 300)
                .iter()
                .map(|line| line.text().trim_end().to_string())
                .collect();
            let text = lines.join("\n");
            let lines: Vec<&str> = if text.trim_end().is_empty() {
                Vec::new()
            } else {
                text.trim_end().split('\n').collect()
            };
            assert!(
                lines.len() <= hero.total_rows,
                "{available_columns}x{available_rows}: measured {} but drew {}",
                hero.total_rows,
                lines.len()
            );
            assert!(
                lines
                    .iter()
                    .all(|line| ubume_text::width(line) <= available_columns as usize)
            );
        }
    }
}
