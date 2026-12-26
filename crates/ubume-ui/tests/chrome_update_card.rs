//! Replays the update card goldens dumped by `parity/ui/chrome_update_card.ts` cell for cell,
//! and ports the reference's `UpdateAvailableCard.test.tsx`.

mod panel_support;

use panel_support::{check_frame, theme};
use serde::Deserialize;
use ubume_layout::render;
use ubume_testkit::{Report, load_golden};
use ubume_ui::chrome::update_available_card::{
    UPDATE_CARD_CONTENT_ROWS, UPDATE_CARD_ROWS, UpdateAvailableCardProps, view,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Props {
    latest_version: String,
    current_version: String,
    update_command: Option<String>,
    width: Option<f64>,
}

#[derive(Deserialize)]
struct Case {
    theme: String,
    columns: usize,
    props: Props,
    frame: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    content_rows: usize,
    rows: usize,
    cases: Vec<Case>,
}

#[test]
fn update_card_frames_match_the_reference() {
    let golden: Golden = load_golden("ui", "chrome_update_card.json");
    let mut report = Report::default();
    report.check(
        || "row constants".to_string(),
        (UPDATE_CARD_CONTENT_ROWS, UPDATE_CARD_ROWS),
        (golden.content_rows, golden.rows),
    );
    for (index, case) in golden.cases.iter().enumerate() {
        let props = UpdateAvailableCardProps {
            latest_version: &case.props.latest_version,
            current_version: &case.props.current_version,
            update_command: case.props.update_command.as_deref(),
            width: case.props.width,
        };
        check_frame(
            &mut report,
            || {
                format!(
                    "case {index} {} {} {:?} {:?} width {:?}",
                    case.theme,
                    case.columns,
                    case.props.latest_version,
                    case.props.update_command,
                    case.props.width
                )
            },
            &view(&props, theme(&case.theme)),
            case.columns,
            &case.frame,
        );
    }
    report.finish("update card");
}

/// The card's rows as plain text at 120 columns.
fn render_card(latest: &str, current: &str, width: Option<f64>, command: Option<&str>) -> String {
    let element = view(
        &UpdateAvailableCardProps {
            latest_version: latest,
            current_version: current,
            update_command: command,
            width,
        },
        theme("purple"),
    );
    render(&element, 120)
        .iter()
        .map(|line| line.text())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn card_renders_all_four_content_lines() {
    let output = render_card("1.0.3", "1.0.2", None, None);
    assert!(output.contains("Update available"));
    assert!(output.contains("Ubume v1.0.3"));
    assert!(output.contains("Using v1.0.2"));
    assert!(output.contains("npm install -g"));
    assert_eq!(output.lines().count(), UPDATE_CARD_ROWS);
}

#[test]
fn card_renders_the_supplied_package_manager_command() {
    let output = render_card(
        "1.0.3",
        "1.0.2",
        None,
        Some("bun add -g @golba98/ubume@latest"),
    );
    assert!(output.contains("bun add -g @golba98/ubume@latest"));
    assert!(!output.contains("npm install -g"));
}

#[test]
fn card_renders_round_border_glyphs() {
    let output = render_card("1.0.3", "1.0.2", None, None);
    assert!(output.contains('╭') || output.contains('╰'));
}

#[test]
fn card_with_width_clamps_long_lines_to_fit_inside_the_box() {
    let output = render_card("1.0.3", "1.0.2", Some(40.0), None);
    assert!(!output.contains("npm install -g ubume@latest --prefer-online"));
    assert!(output.contains("npm install"));
    assert!(output.lines().all(|line| ubume_text::width(line) <= 40));
}

#[test]
fn card_without_width_renders_without_truncation() {
    let output = render_card("2.0.0", "1.9.9", None, None);
    assert!(output.contains("@latest"));
    assert!(output.contains("2.0.0"));
    assert!(output.contains("1.9.9"));
}

#[test]
fn card_handles_unusual_version_strings_gracefully() {
    let output = render_card("10.20.300", "9.99.999", None, None);
    assert!(output.contains("10.20.300"));
    assert!(output.contains("9.99.999"));
}
