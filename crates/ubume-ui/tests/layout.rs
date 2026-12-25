//! Replays the layout goldens dumped from the reference by `parity/ui/layout.ts`.

use serde::Deserialize;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::{
    ActivePanelLayout, AppLayoutBudget, AppLayoutBudgetParams, Layout, LayoutMode, PanelLayout,
    PickerPanelGeometryInput, StartupHeaderMode, TerminalViewport, advance_terminal_viewport,
    compute_app_layout_budget, content_width, create_layout_snapshot, create_terminal_viewport,
    resolve_picker_panel_geometry, resolve_startup_header_mode, shell_height, shell_width,
    usable_shell_width,
};

type Dim = Option<u16>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Constants {
    min_terminal_cols: usize,
    min_terminal_rows: usize,
    min_viewport_cols: usize,
    min_viewport_rows: usize,
    resize_interval_ms: u64,
    transcript_content_indent: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BudgetCase {
    cols: Dim,
    rows: Dim,
    composer_rows: Option<usize>,
    panel_hint_rows: usize,
    header_rows: Option<usize>,
    header_gap_rows: Option<usize>,
    no_logo: bool,
    budget: Vec<usize>,
}

#[derive(Deserialize)]
struct Step {
    cols: Dim,
    rows: Dim,
    resizing: bool,
    viewport: Vec<Option<u64>>,
}

#[derive(Deserialize)]
struct Sequence {
    cols: Dim,
    rows: Dim,
    snapshot: Vec<Option<u64>>,
    viewport: Vec<Option<u64>>,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PanelLayoutCase {
    mode: String,
    available_rows: usize,
    available_cols: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActiveCase {
    width: usize,
    height: usize,
    available_rows: usize,
    available_cols: usize,
}

#[derive(Deserialize)]
struct LayoutCase {
    cols: usize,
    rows: usize,
    mode: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PickerCase {
    layout: Option<LayoutCase>,
    content_width: Option<usize>,
    panel_layout: Option<PanelLayoutCase>,
    context_panel_layout: Option<PanelLayoutCase>,
    active_panel_layout: Option<ActiveCase>,
    available_rows: Option<usize>,
    min_panel_width: usize,
    min_available_cols: usize,
    no_logo: bool,
    geometry: Vec<usize>,
}

#[derive(Deserialize)]
struct Golden {
    constants: Constants,
    widths: Vec<(usize, usize)>,
    heights: Vec<usize>,
    grid: Vec<Vec<Vec<usize>>>,
    budgets: Vec<BudgetCase>,
    startup: Vec<(Dim, Dim, usize, usize, usize)>,
    usable: Vec<(Dim, usize, usize)>,
    sequences: Vec<Sequence>,
    pickers: Vec<PickerCase>,
}

fn mode_index(mode: LayoutMode) -> usize {
    match mode {
        LayoutMode::Compact => 0,
        LayoutMode::Regular => 1,
        LayoutMode::Expanded => 2,
    }
}

fn mode_named(name: &str) -> LayoutMode {
    match name {
        "compact" => LayoutMode::Compact,
        "regular" => LayoutMode::Regular,
        "expanded" => LayoutMode::Expanded,
        other => panic!("unknown layout mode {other}"),
    }
}

fn budget_row(budget: &AppLayoutBudget) -> Vec<usize> {
    let chrome = budget.bottom_chrome_budget;
    vec![
        mode_index(budget.mode),
        budget.rows,
        budget.cols,
        budget.header_rows,
        budget.header_gap_rows,
        budget.panel_stage_padding_y,
        budget.active_panel_rows,
        budget.active_panel_cols,
        chrome.runtime_metadata_rows,
        chrome.composer_rows,
        chrome.transient_status_rows,
        chrome.bottom_padding_rows,
        chrome.total_rows,
        budget.composer_rows,
        usize::from(budget.show_normal_logo),
        usize::from(budget.show_compact_header),
        usize::from(budget.place_metadata_beside_logo),
        usize::from(budget.place_metadata_below_logo),
        budget.transcript_rows,
        budget.panel_rows,
        usize::from(budget.show_panel_column_headers),
    ]
}

fn viewport_row(viewport: &TerminalViewport) -> Vec<Option<u64>> {
    vec![
        Some(viewport.cols as u64),
        Some(viewport.rows as u64),
        Some(mode_index(viewport.mode) as u64),
        viewport.raw_cols.map(u64::from),
        viewport.raw_rows.map(u64::from),
        Some(viewport.content_width as u64),
        Some(u64::from(viewport.is_cramped)),
        Some(u64::from(viewport.unstable)),
        Some(viewport.layout_epoch),
        Some(u64::from(viewport.is_resizing)),
    ]
}

/// The axis value at an index: the first entry is an unreported size, then 0, 1, 2, …
fn axis(index: usize) -> Dim {
    index
        .checked_sub(1)
        .map(|value| u16::try_from(value).expect("axis fits"))
}

#[test]
fn layout_matches_the_reference_at_every_size() {
    let golden: Golden = load_golden("ui", "layout.json");
    let mut report = Report::default();

    let constants = &golden.constants;
    report.check(
        || "constants".into(),
        (
            ubume_ui::layout::MIN_TERMINAL_COLS,
            ubume_ui::layout::MIN_TERMINAL_ROWS,
            ubume_ui::layout::MIN_VIEWPORT_COLS,
            ubume_ui::layout::MIN_VIEWPORT_ROWS,
            ubume_term::RESIZE_INTERVAL.as_millis() as u64,
            ubume_ui::layout::TRANSCRIPT_CONTENT_INDENT,
        ),
        (
            constants.min_terminal_cols,
            constants.min_terminal_rows,
            constants.min_viewport_cols,
            constants.min_viewport_rows,
            constants.resize_interval_ms,
            constants.transcript_content_indent,
        ),
    );

    assert_eq!((golden.widths.len(), golden.heights.len()), (202, 82));
    for (index, want) in golden.widths.iter().enumerate() {
        let cols = axis(index);
        report.check(
            || format!("widths for {cols:?} columns"),
            (shell_width(cols), content_width(cols)),
            *want,
        );
    }
    for (index, want) in golden.heights.iter().enumerate() {
        let rows = axis(index);
        report.check(
            || format!("shell height for {rows:?} rows"),
            shell_height(rows),
            *want,
        );
    }
    for (col_index, column) in golden.grid.iter().enumerate() {
        for (row_index, want) in column.iter().enumerate() {
            let (cols, rows) = (axis(col_index), axis(row_index));
            let budget = compute_app_layout_budget(AppLayoutBudgetParams {
                cols,
                rows,
                ..AppLayoutBudgetParams::default()
            });
            report.check(
                || format!("budget at {cols:?}x{rows:?}"),
                &budget_row(&budget),
                want,
            );
        }
    }

    for case in &golden.budgets {
        let params = AppLayoutBudgetParams {
            cols: case.cols,
            rows: case.rows,
            composer_rows: case.composer_rows,
            panel_hint_rows: case.panel_hint_rows,
            header_rows: case.header_rows,
            header_gap_rows: case.header_gap_rows,
            no_ascii_logo: case.no_logo,
        };
        report.check(
            || format!("budget for {params:?}"),
            &budget_row(&compute_app_layout_budget(params)),
            &case.budget,
        );
    }

    for (cols, rows, intro_rows, composer_rows, want) in &golden.startup {
        let mode = resolve_startup_header_mode(*cols, *rows, *intro_rows, *composer_rows);
        let index = match mode {
            StartupHeaderMode::Large => 0,
            StartupHeaderMode::Compact => 1,
            StartupHeaderMode::Tiny => 2,
        };
        report.check(
            || format!("startup header at {cols:?}x{rows:?}, intro {intro_rows}, composer {composer_rows}"),
            index,
            *want,
        );
    }

    for (cols, reserved, want) in &golden.usable {
        report.check(
            || format!("usable width {cols:?} less {reserved}"),
            usable_shell_width(*cols, *reserved),
            *want,
        );
    }

    for (index, sequence) in golden.sequences.iter().enumerate() {
        let snapshot = create_layout_snapshot(sequence.cols, sequence.rows, None);
        report.check(
            || format!("sequence {index}: snapshot"),
            &viewport_row(&snapshot),
            &sequence.snapshot,
        );
        let mut viewport = create_terminal_viewport(sequence.cols, sequence.rows, None, false);
        report.check(
            || format!("sequence {index}: first viewport"),
            &viewport_row(&viewport),
            &sequence.viewport,
        );
        for (step_index, step) in sequence.steps.iter().enumerate() {
            viewport = advance_terminal_viewport(&viewport, step.cols, step.rows, step.resizing);
            report.check(
                || {
                    format!(
                        "sequence {index} step {step_index}: {:?}x{:?}",
                        step.cols, step.rows
                    )
                },
                &viewport_row(&viewport),
                &step.viewport,
            );
        }
    }

    for (index, case) in golden.pickers.iter().enumerate() {
        let panel = |panel: &PanelLayoutCase| PanelLayout {
            mode: mode_named(&panel.mode),
            available_rows: panel.available_rows,
            available_cols: panel.available_cols,
        };
        let input = PickerPanelGeometryInput {
            layout: case.layout.as_ref().map(|layout| Layout {
                cols: layout.cols,
                rows: layout.rows,
                mode: mode_named(&layout.mode),
            }),
            // The reference reads the content width off the layout object, so it only exists
            // when there is a layout.
            content_width: case.layout.as_ref().and(case.content_width),
            panel_layout: case.panel_layout.as_ref().map(panel),
            context_panel_layout: case.context_panel_layout.as_ref().map(panel),
            active_panel_layout: case.active_panel_layout.as_ref().map(|active| {
                ActivePanelLayout {
                    width: active.width,
                    height: active.height,
                    available_rows: active.available_rows,
                    available_cols: active.available_cols,
                }
            }),
            available_rows: case.available_rows,
            min_panel_width: case.min_panel_width,
            min_available_cols: case.min_available_cols,
            no_ascii_logo: case.no_logo,
        };
        let geometry = resolve_picker_panel_geometry(input);
        report.check(
            || format!("picker geometry {index}: {input:?}"),
            vec![
                geometry.shell_width,
                mode_index(geometry.panel_layout.mode),
                geometry.panel_layout.available_rows,
                geometry.panel_layout.available_cols,
                geometry.panel_width,
                geometry.inner_width,
            ],
            case.geometry.clone(),
        );
    }

    report.finish("layout");
}
