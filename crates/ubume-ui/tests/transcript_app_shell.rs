//! Replays `golden/ui/transcript_app_shell.json`: the reference's real `AppShell` (the overlay
//! shell) drawn by Ink around a stand-in panel and composer, against [`app_shell::view`], with
//! the sizes the shell gave the panel. Also ports the reference's pure helper tests for the
//! spacer rows.

mod panel_support;
mod transcript_support;

use panel_support::{check_frame, theme};
use serde::Deserialize;
use serde_json::Value;
use transcript_support::summary_of;
use ubume_core::codex::codex_auth::CodexAuthState;
use ubume_core::config::settings::HeaderConfig;
use ubume_core::env::{Env, Platform};
use ubume_layout::{BoxNode, Element, FlexDirection, TextNode};
use ubume_testkit::{Report, load_golden};
use ubume_ui::chrome::app_shell::{
    AppShellProps, calculate_cold_start_spacer_rows, calculate_header_to_content_gap_rows,
    calculate_native_spacer_rows, view,
};
use ubume_ui::chrome::top_header::UpdateAvailableInfo;
use ubume_ui::layout::{Layout, LayoutMode, create_layout_snapshot, create_terminal_viewport};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateJson {
    latest_version: String,
    current_version: String,
    update_command: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    screen: String,
    theme: String,
    cols: usize,
    rows: usize,
    auth_state: CodexAuthState,
    header_config: HeaderConfig,
    update: Option<UpdateJson>,
    summary: Value,
    workspace_label: String,
    composer_rows: usize,
    hint: bool,
    panel_rows: usize,
    env: std::collections::BTreeMap<String, String>,
    frame: String,
    contexts: Value,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

fn lines(count: usize, text: impl Fn(usize) -> String) -> Element {
    BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .children((0..count).map(|i| TextNode::new(text(i))))
        .into()
}

#[test]
fn overlay_shell_matches_the_reference() {
    let golden: Golden = load_golden("ui", "transcript_app_shell.json");
    let mut report = Report::default();
    let mut shown = 0;
    let mut cramped = 0;
    for (number, case) in golden.cases.iter().enumerate() {
        let env = Env::from_pairs(Platform::Linux, case.env.iter());
        let update = case.update.as_ref().map(|update| UpdateAvailableInfo {
            latest_version: update.latest_version.clone(),
            current_version: update.current_version.clone(),
            update_command: update.update_command.clone(),
        });
        let summary = summary_of(&case.summary);
        let viewport = create_terminal_viewport(
            u16::try_from(case.cols).ok(),
            u16::try_from(case.rows).ok(),
            None,
            false,
        );
        let composer_rows = case.composer_rows;
        let composer = lines(composer_rows, |i| {
            if i == 0 {
                "│ ❯ composer".to_string()
            } else {
                format!("  composer row {}", i + 1)
            }
        });
        let hint: Option<Element> = case.hint.then(|| TextNode::new("hint: press Enter").into());
        let mut seen: Option<ubume_ui::chrome::app_shell::PanelContexts> = None;
        let element = view(
            AppShellProps {
                layout: viewport,
                auth_state: case.auth_state,
                workspace_label: &case.workspace_label,
                runtime_summary: summary.as_ref(),
                header_config: case.header_config,
                update_available: update.as_ref(),
                composer,
                composer_rows,
                panel_hint: hint,
                theme: theme(&case.theme),
                env: &env,
            },
            |contexts| {
                seen = Some(*contexts);
                lines(case.panel_rows, |i| {
                    format!("panel row {} {}", i + 1, "=".repeat(i))
                })
            },
        );
        let what = || {
            format!(
                "case {number}: {} {} {}x{} panel {} composer {} hint {} env {:?}",
                case.screen,
                case.theme,
                case.cols,
                case.rows,
                case.panel_rows,
                composer_rows,
                case.hint,
                case.env
            )
        };
        check_frame(&mut report, what, &element, case.cols, &case.frame);
        match (&seen, case.contexts.is_null()) {
            (None, true) => cramped += 1,
            (Some(got), false) => {
                shown += 1;
                let want = &case.contexts;
                let number_of = |value: &Value| value.as_u64().unwrap_or(u64::MAX) as usize;
                report.check(
                    || format!("{}: panel rows", what()),
                    got.available_rows,
                    number_of(&want["panelAvailableRows"]),
                );
                let active = &want["activePanelLayout"];
                report.check(
                    || format!("{}: active panel layout", what()),
                    (
                        got.active_panel_layout.width,
                        got.active_panel_layout.height,
                        got.active_panel_layout.available_rows,
                        got.active_panel_layout.available_cols,
                    ),
                    (
                        number_of(&active["width"]),
                        number_of(&active["height"]),
                        number_of(&active["availableRows"]),
                        number_of(&active["availableCols"]),
                    ),
                );
                let panel = &want["panelLayout"];
                report.check(
                    || format!("{}: panel layout", what()),
                    (
                        got.panel_layout.mode.as_str().to_string(),
                        got.panel_layout.available_rows,
                        got.panel_layout.available_cols,
                    ),
                    (
                        panel["mode"].as_str().unwrap_or("").to_string(),
                        number_of(&panel["availableRows"]),
                        number_of(&panel["availableCols"]),
                    ),
                );
            }
            (got, want_null) => report.check(
                || format!("{}: panel built only when not cramped", what()),
                got.is_some(),
                !want_null,
            ),
        }
    }
    assert!(shown > 400, "only {shown} shells with a panel");
    assert!(cramped >= 5, "only {cramped} cramped shells");
    report.finish("transcript app shell");
}

fn layout(cols: usize, rows: usize) -> Layout {
    create_layout_snapshot(u16::try_from(cols).ok(), u16::try_from(rows).ok(), None).layout()
}

#[test]
fn native_spacer_subtracts_persistent_transcript_rows_before_anchoring_the_composer() {
    let spacer = calculate_native_spacer_rows(30.0, 10.0, 5.0, 4.0, 2.0);
    assert_eq!(spacer, 9.0);
    assert_eq!(10.0 + 4.0 + 2.0 + spacer + 5.0, 30.0);
}

#[test]
fn native_spacer_clamps_when_model_update_events_fill_the_body() {
    assert_eq!(calculate_native_spacer_rows(24.0, 9.0, 5.0, 12.0, 0.0), 0.0);
}

#[test]
fn cold_start_header_gap_adapts_to_terminal_height() {
    // micro 17-row: measureTopHeaderRows=1, headerToContentGap=0, shellHeight=16
    assert_eq!(
        calculate_cold_start_spacer_rows(16, 1, 4, LayoutMode::Compact, 9),
        1
    );
    // full 30-row medium: header 8, composer 7, shell 29
    assert_eq!(
        calculate_cold_start_spacer_rows(29, 8, 7, LayoutMode::Regular, 11),
        1
    );
    // full 40-row tall: header 9, composer 7, shell 39
    assert_eq!(
        calculate_cold_start_spacer_rows(39, 9, 7, LayoutMode::Regular, 20),
        1
    );
}

#[test]
fn cold_start_header_gap_is_capped_by_available_rows() {
    assert_eq!(
        calculate_cold_start_spacer_rows(39, 9, 7, LayoutMode::Regular, 2),
        1
    );
    assert_eq!(
        calculate_cold_start_spacer_rows(39, 9, 7, LayoutMode::Regular, 0),
        0
    );
}

#[test]
fn header_to_content_gap_is_reserved_outside_the_hero() {
    assert_eq!(calculate_header_to_content_gap_rows(&layout(120, 40)), 1);
    assert_eq!(calculate_header_to_content_gap_rows(&layout(39, 13)), 0);
}

// The overlay tests of the reference's `AppShell.test.tsx`. The reference draws the real
// bottom composer; here a stand-in with the same visible texts takes its place.

const COMPOSER_TEXT: [&str; 3] = ["╭──────────╮", "│ ❯ Ask Ubume", "gpt-5.4 (medium)  · Auto"];

/// The text an overlay shell draws at `cols` x `rows` around `panel`, one string per row.
fn draw(cols: usize, rows: usize, panel: Element) -> Vec<String> {
    let env = Env::new(Platform::Linux);
    let viewport = create_terminal_viewport(
        u16::try_from(cols).ok(),
        u16::try_from(rows).ok(),
        None,
        false,
    );
    let composer = lines(COMPOSER_TEXT.len(), |i| COMPOSER_TEXT[i].to_string());
    let summary = summary_of(&serde_json::json!({
        "providerLabel": "Ubume Core", "model": "gpt-5.4", "reasoningLabel": "medium",
        "modeLabel": "Auto", "sandboxLabel": "", "approvalLabel": "", "networkLabel": "",
        "writableRootsLabel": "",
    }));
    let element = view(
        AppShellProps {
            layout: viewport,
            auth_state: CodexAuthState::Authenticated,
            workspace_label: "C:\\Development\\1-JavaScript\\13-Custom CLI",
            runtime_summary: summary.as_ref(),
            header_config: HeaderConfig::default(),
            update_available: None,
            composer,
            composer_rows: COMPOSER_TEXT.len(),
            panel_hint: None,
            theme: theme("purple"),
            env: &env,
        },
        |_| panel,
    );
    let drawn = ubume_layout::render_to_string(&element, cols);
    let height = drawn.split('\n').count() as u16;
    ubume_testkit::Grid::from_ansi(&drawn, cols as u16, height).text()
}

fn text_of(rows: &[String]) -> String {
    rows.join("\n")
}

#[test]
fn does_not_render_a_passive_update_notice() {
    let text = text_of(&draw(120, 40, TextNode::new("panel").into()));
    assert!(!text.contains("Update available: Ubume"));
    assert!(!text.contains("Run: npm install -g @golba98/ubume@latest"));
}

#[test]
fn non_main_screens_center_the_active_panel_and_keep_the_composer_visible() {
    let text = text_of(&draw(100, 30, TextNode::new("Theme panel").into()));
    assert!(text.contains("Theme panel"));
    assert!(text.contains("gpt-5.4 (medium)"));
}

#[test]
fn overlay_panels_at_100x22_prioritize_visible_options_over_the_large_logo() {
    let panel = lines(4, |i| {
        [
            "Midnight Purple",
            "Codex the Black",
            "Dracula Night",
            "Deep Oceanic",
        ][i]
            .to_string()
    });
    let text = text_of(&draw(100, 22, panel));
    assert!(text.contains("Ubume v"));
    assert!(!text.contains("██████"));
    for option in [
        "Midnight Purple",
        "Codex the Black",
        "Dracula Night",
        "Deep Oceanic",
    ] {
        assert!(text.contains(option), "{option} is visible");
    }
    assert!(text.contains("Ask Ubume"));
    assert!(text.contains("gpt-5.4 (medium)"));
}

#[test]
fn panel_content_updates_while_the_active_screen_is_unchanged() {
    // The shell holds no state, so a new panel is simply what the next call draws.
    let first = text_of(&draw(100, 30, TextNode::new("Loading model list").into()));
    let second = text_of(&draw(
        100,
        30,
        TextNode::new("Interactive model list").into(),
    ));
    assert!(first.contains("Loading model list"));
    assert!(second.contains("Interactive model list"));
    assert!(!second.contains("Loading model list"));
}

#[test]
fn model_picker_renders_as_a_compact_command_panel_with_composer() {
    let text = text_of(&draw(
        120,
        30,
        TextNode::new("Select model command panel").into(),
    ));
    assert!(text.contains("Select model command panel"));
    assert!(text.contains("Ubume v"));
    assert!(text.contains("gpt-5.4 (medium)"));
}

#[test]
fn settings_panel_renders_below_the_header() {
    let rows = draw(120, 40, TextNode::new("Settings panel marker").into());
    let header = rows
        .iter()
        .position(|row| row.contains("Ubume v"))
        .expect("header");
    let panel = rows
        .iter()
        .position(|row| row.contains("Settings panel marker"))
        .expect("panel");
    assert!(header < panel);
}

#[test]
fn panel_height_is_bounded_on_cold_start() {
    let rows = draw(120, 40, TextNode::new("Transient Picker").into());
    assert!(rows.iter().any(|row| row.contains("Transient Picker")));
    assert!(
        rows.len() <= 40,
        "the shell never draws more rows than the terminal has"
    );
}

#[test]
fn overlay_shells_take_no_history_and_stay_complete_through_resizes() {
    // The reference's `AppShellResize.test.tsx` checks that an overlay shell never reads the
    // transcript events it is given. This shell is not given any, so what remains to check is
    // that the panel and the composer are drawn at each of the sizes the reference visits.
    for (cols, rows) in [(100, 22), (160, 40), (60, 20), (100, 22), (60, 20)] {
        let text = text_of(&draw(cols, rows, TextNode::new("Resume fixture").into()));
        assert!(text.contains("Resume fixture"), "{cols}x{rows}");
        assert!(text.contains("Ask Ubume"), "{cols}x{rows}");
    }
}
